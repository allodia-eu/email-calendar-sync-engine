//! Storing an answer, which may be the only copy of the next refresh token.
//!
//! The issuer has replaced the token in the record by then, so everybody else who reads the record
//! would present a spent one. A store that fails is therefore asked again under the guard for 20 s,
//! and after that from a task of its own, whether or not anybody calls. The write needs no guard:
//! it is made only over the record the answer is for.

use std::{sync::Arc, time::Duration};

use engine_provider::Secret;
use tokio::time::{Instant, sleep, sleep_until, timeout, timeout_at};

use crate::{
    GrantError, GrantRecord, GrantedScopes, Timestamp,
    grant::Inner,
    ports::{AttemptResult, LONGEST_HOLD, PortError, RefreshEvent},
    record::Expected,
    schedule::Outcome,
    token::Answer,
};

/// How long the store is asked again before the guard is let go of, and the first and the longest
/// pause between two tries.
const UNDER_GUARD: Duration = Duration::from_secs(20);
/// How long the last of those tries has: a store that works on another thread is never done at
/// once.
const LAST_TRY: Duration = Duration::from_secs(2);
const FIRST_PAUSE: Duration = Duration::from_millis(100);
const LONGEST_PAUSE: Duration = Duration::from_secs(1);
/// How long one write may take after that.
const ONE_WRITE: Duration = Duration::from_secs(20);
/// The pauses after that, the last of them for as long as the process runs.
const LATER: [Duration; 4] = [
    Duration::from_secs(5),
    Duration::from_secs(10),
    Duration::from_secs(30),
    Duration::from_secs(60),
];

/// An answer that is not stored yet, and what it was the answer to.
pub(crate) struct Unsaved {
    /// The record as it was when the request went out.
    committed: Expected,
    answer: Answer,
    came_at: Timestamp,
    unanswered_before: u64,
}

impl Unsaved {
    pub(crate) fn new(
        committed: Expected,
        answer: Answer,
        came_at: Timestamp,
        unanswered_before: u64,
    ) -> Arc<Self> {
        Arc::new(Self {
            committed,
            answer,
            came_at,
            unanswered_before,
        })
    }

    /// What the answer makes of `record`; `None` when it is not this answer's to change.
    ///
    /// Another refresh token exists nowhere else, so it counts whatever else happened to the one it
    /// replaces. Any other answer counts over the very state its request left: a write that landed
    /// and reported a failure is not made again, and an answer that another process's request has
    /// overtaken replaces nothing newer.
    fn over(&self, record: &GrantRecord) -> Option<GrantRecord> {
        let presented = self.committed.refresh_token();
        let brings_another = self
            .refresh_token()
            .is_some_and(|token| token.expose() != presented.expose());
        let counts = if brings_another {
            record.is(&self.committed)
        } else {
            record.is_still(&self.committed)
        };
        if !counts {
            return None;
        }
        let now = self.came_at;
        match &self.answer {
            Answer::Tokens(tokens) => Some(record.refreshed(tokens, now)),
            Answer::RefreshTokenOnly(token) => Some(record.rotated(token, now)),
            _ => Some(record.answered(self.outcome()?, now)),
        }
    }

    /// Whether `record` is what this answer made of the one its request left.
    fn is_in(&self, record: &GrantRecord) -> bool {
        if let Answer::Tokens(tokens) = &self.answer {
            // The expiry as well: an issuer may give the access token there was a longer life.
            let landed = record.access_token().is_some_and(|stored| {
                stored.is(tokens.access_token()) && stored.expires_at() == tokens.expires_at()
            });
            return landed && record.generation() == self.committed.generation();
        }
        self.outcome().is_some_and(|outcome| {
            let token = self.refresh_token();
            record.is_still(&self.committed.answered(token, outcome, self.came_at))
        })
    }

    fn refresh_token(&self) -> Option<&Secret> {
        match &self.answer {
            Answer::Tokens(tokens) => tokens.refresh_token(),
            Answer::RefreshTokenOnly(token) => Some(token),
            _ => None,
        }
    }

    /// What the schedule makes of an answer without an access token.
    fn outcome(&self) -> Option<Outcome> {
        match &self.answer {
            Answer::RefreshTokenOnly(_) => Some(Outcome::Granted(None)),
            Answer::Refused(_) => Some(Outcome::Refused),
            Answer::Throttled(wait) => Some(Outcome::Throttled(*wait)),
            Answer::Temporary(_) => Some(Outcome::Temporary),
            Answer::Declined(_) => Some(Outcome::Declined),
            Answer::Tokens(_) | Answer::Unreadable(_) => None,
        }
    }

    fn result(&self) -> AttemptResult {
        match &self.answer {
            Answer::Tokens(tokens) => AttemptResult::Refreshed {
                granted: GrantedScopes::from_refresh(tokens.scope()),
            },
            Answer::RefreshTokenOnly(_) => {
                AttemptResult::NoAnswer("a success without an access token".to_owned())
            }
            Answer::Refused(error) => AttemptResult::Refused(error.clone()),
            Answer::Throttled(_) => AttemptResult::Throttled,
            Answer::Temporary(error) | Answer::Declined(error) => {
                AttemptResult::Declined(error.clone())
            }
            Answer::Unreadable(why) => AttemptResult::NoAnswer(why.clone()),
        }
    }
}

impl Inner {
    /// Stores `unsaved`, which has just come.
    pub(crate) async fn settle(&self, unsaved: Arc<Unsaved>) -> Result<(), GrantError> {
        // In memory first: whatever ends this attempt, the answer is not lost with it.
        self.memory().unsaved = Some(Arc::clone(&unsaved));
        self.keep_storing(unsaved).await
    }

    /// Stores the answer an earlier attempt could not. Until that works nothing is presented: the
    /// token in the record is the one that answer replaced.
    pub(crate) async fn save_what_was_not(&self) -> Result<(), GrantError> {
        let unsaved = self.memory().unsaved.clone();
        match unsaved {
            Some(unsaved) => self.keep_storing(unsaved).await,
            None => Ok(()),
        }
    }

    /// Asks a store that fails again, for as long as the guard may be held.
    async fn keep_storing(&self, unsaved: Arc<Unsaved>) -> Result<(), GrantError> {
        let until = Instant::now() + UNDER_GUARD;
        let mut pause = FIRST_PAUSE;
        // Its own reason says more than that time ran out.
        let mut error = PortError::new("the store did not answer in time");
        loop {
            match timeout_at(until + LAST_TRY, self.store_answer(&unsaved)).await {
                Ok(Ok(())) => return Ok(()),
                Ok(Err(said)) => error = said,
                Err(_) => {}
            }
            // Stored by another task meanwhile, which has reported it.
            if !self.waits(&unsaved) {
                return Ok(());
            }
            if Instant::now() >= until {
                let result = AttemptResult::NotStored(error.clone());
                self.report(unsaved.unanswered_before, result, false);
                return Err(GrantError::Store(error));
            }
            sleep_until(until.min(Instant::now() + pause)).await;
            pause = LONGEST_PAUSE.min(pause * 2);
        }
    }

    /// Goes on storing what the store did not take, in a task of its own that ends when no answer
    /// waits any more.
    pub(crate) fn save_later(self: &Arc<Self>) {
        let mut memory = self.memory();
        let saving = memory.saver.as_ref();
        if memory.unsaved.is_none() || saving.is_some_and(|saver| !saver.is_finished()) {
            return;
        }
        let inner = Arc::clone(self);
        memory.saver = Some(tokio::spawn(async move {
            let last = LATER[LATER.len() - 1];
            for pause in LATER.into_iter().chain(std::iter::repeat(last)) {
                if inner.next_to_save().is_none() {
                    return;
                }
                sleep(pause).await;
                // Another may have come while this slept.
                let Some(unsaved) = inner.next_to_save() else {
                    return;
                };
                // Whatever keeps it from being stored, there is a next time.
                let write = timeout(ONE_WRITE, inner.store_answer(&unsaved));
                let _ = inner.while_awake(write).await;
            }
        }));
    }

    /// The answer that waits. When there is none the task that asks is over, which is decided in
    /// one step with it: an answer that comes a moment later gets a task of its own.
    fn next_to_save(&self) -> Option<Arc<Unsaved>> {
        let mut memory = self.memory();
        if memory.unsaved.is_none() {
            memory.saver = None;
        }
        memory.unsaved.clone()
    }

    /// Does `work` in time the system gives, and drops it when that is over: a store may lock a
    /// file for the length of a write. `None` when there was no time, or not enough.
    pub(crate) async fn while_awake<T>(&self, work: impl Future<Output = T>) -> Option<T> {
        let awake = self.ports.suspension.hold()?;
        let left = awake.remaining().unwrap_or(LONGEST_HOLD);
        // `work` moves into the statement, so it is dropped before the hold is.
        tokio::select! {
            biased;
            () = awake.ending() => None,
            done = timeout(left, work) => done.ok(),
        }
    }

    /// Whether `unsaved` is still to be stored.
    fn waits(&self, unsaved: &Arc<Unsaved>) -> bool {
        let memory = self.memory();
        let waiting = memory.unsaved.as_ref();
        waiting.is_some_and(|waiting| Arc::ptr_eq(waiting, unsaved))
    }

    /// Stores `unsaved` once, over the record it is the answer for. One whose record is gone or
    /// another's is dropped, which is a success.
    async fn store_answer(&self, unsaved: &Arc<Unsaved>) -> Result<(), PortError> {
        let sign_ins = self.memory().sign_ins;
        let written = self.rewrite(&|record| unsaved.over(record)).await?;
        let record = match written {
            Some(record) => Some(record),
            // Written already, by a write that reported a failure, or not this answer's any more.
            None => match self.stored().await {
                Ok(record) => Some(record).filter(|record| unsaved.is_in(record)),
                Err(GrantError::Store(error)) => return Err(error),
                Err(_) => None,
            },
        };
        let mut memory = self.memory();
        // Whoever takes it out of memory reports it, and nobody else.
        let waiting = memory.unsaved.as_ref();
        if !waiting.is_some_and(|waiting| Arc::ptr_eq(waiting, unsaved)) {
            return Ok(());
        }
        memory.unsaved = None;
        let Some(record) = record else {
            drop(memory);
            self.report(unsaved.unanswered_before, AttemptResult::Dropped, false);
            return Ok(());
        };
        let result = unsaved.result();
        match &result {
            // The person signed in again since it was stored: it is not about that sign-in.
            _ if memory.sign_ins != sign_ins => {}
            AttemptResult::Refused(error) | AttemptResult::Declined(error) => {
                memory.said = Some(error.clone());
            }
            AttemptResult::Refreshed { .. } => memory.said = None,
            _ => {}
        }
        drop(memory);
        let asks = record.state().notice;
        self.report(unsaved.unanswered_before, result, asks);
        Ok(())
    }

    pub(crate) fn report(
        &self,
        unanswered_before: u64,
        result: AttemptResult,
        asks_to_sign_in: bool,
    ) {
        if let Some(observer) = &self.ports.observer {
            observer.observed(&RefreshEvent {
                grant: self.id.clone(),
                unanswered_before,
                result,
                asks_to_sign_in,
            });
        }
    }
}
