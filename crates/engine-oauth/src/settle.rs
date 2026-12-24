//! Storing an answer, which may be the only copy of the next refresh token.
//!
//! The issuer has replaced the token in the record by then, so everybody else who reads the record
//! would present a spent one. A store that fails is therefore asked again under the guard, for a
//! few seconds at a time that is bounded, and after that from a task of its own, whether or not
//! anybody calls. The write needs no guard: it is made only over the record the answer is for.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use tokio::time::{Instant, sleep, timeout_at};

use crate::{
    GrantError, GrantRecord, GrantedScopes, Timestamp,
    grant::Inner,
    ports::{AttemptResult, PortError, RefreshEvent},
    record::Expected,
    schedule::Outcome,
    token::Answer,
};

/// How long the store is asked again before the guard is let go of, and the first pause between.
const UNDER_GUARD: Duration = Duration::from_secs(20);
const FIRST_PAUSE: Duration = Duration::from_millis(100);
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
    /// Tokens count whatever else happened to the same refresh token. Any other answer counts once,
    /// over the very state its request left: a write that landed and reported a failure is not
    /// made again, and neither is one that another process's request has overtaken.
    fn over(&self, record: &GrantRecord) -> Option<GrantRecord> {
        if !record.is(&self.committed) {
            return None;
        }
        let now = self.came_at;
        let outcome = match &self.answer {
            Answer::Tokens(tokens) => {
                let landed = record
                    .access_token()
                    .is_some_and(|stored| stored.is(tokens.access_token()));
                return (!landed).then(|| record.refreshed(tokens, now));
            }
            Answer::RefreshTokenOnly(token)
                if token.expose() != self.committed.refresh_token().expose() =>
            {
                return Some(record.rotated(token, now));
            }
            Answer::RefreshTokenOnly(_) => Outcome::Granted(None),
            Answer::Refused(_) => Outcome::Refused,
            Answer::Throttled(wait) => Outcome::Throttled(*wait),
            Answer::Temporary(_) => Outcome::Temporary,
            Answer::Declined(_) => Outcome::Declined,
            Answer::Unreadable(_) => return None,
        };
        record
            .is_still(&self.committed)
            .then(|| match &self.answer {
                Answer::RefreshTokenOnly(token) => record.rotated(token, now),
                _ => record.answered(outcome, now),
            })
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
    /// Stores `unsaved`, asking a store that fails again for as long as the guard may be held.
    pub(crate) async fn settle(&self, unsaved: Arc<Unsaved>) -> Result<(), GrantError> {
        // In memory first: whatever ends this attempt, the answer is not lost with it.
        self.memory().unsaved = Some(Arc::clone(&unsaved));
        let until = Instant::now() + UNDER_GUARD;
        let mut pause = FIRST_PAUSE;
        loop {
            let stored = timeout_at(until, self.store_answer(&unsaved)).await;
            let error = match stored {
                Ok(Ok(())) => return Ok(()),
                Ok(Err(error)) => error,
                Err(_) => PortError::new("the store did not answer in time"),
            };
            if Instant::now() + pause >= until {
                let result = AttemptResult::NotStored(error.clone());
                self.report(unsaved.unanswered_before, result, false);
                return Err(GrantError::Store(error));
            }
            sleep(pause).await;
            pause *= 2;
        }
    }

    /// Stores the answer an earlier attempt could not. Until that works nothing is presented: the
    /// token in the record is the one that answer replaced.
    pub(crate) async fn save_what_was_not(&self) -> Result<(), GrantError> {
        let unsaved = self.memory().unsaved.clone();
        match unsaved {
            Some(unsaved) => self.settle(unsaved).await,
            None => Ok(()),
        }
    }

    /// Goes on storing an answer the store did not take, in a task of its own that ends when it
    /// has, or when the sign-in is another.
    pub(crate) fn save_later(self: &Arc<Self>) {
        if self.memory().unsaved.is_none() || self.saving.swap(true, Ordering::AcqRel) {
            return;
        }
        let inner = Arc::clone(self);
        tokio::spawn(async move {
            let _saving = Saving(&inner.saving);
            let last = LATER[LATER.len() - 1];
            for pause in LATER.into_iter().chain(std::iter::repeat(last)) {
                sleep(pause).await;
                let Some(unsaved) = inner.memory().unsaved.clone() else {
                    return;
                };
                // Held off like an attempt: a store may lock a file for the length of a write.
                let Some(_awake) = inner.ports.suspension.hold() else {
                    continue;
                };
                if inner.store_answer(&unsaved).await.is_ok() {
                    return;
                }
            }
        });
    }

    /// Stores `unsaved` once, over the record it is the answer for. One whose record is gone or
    /// another's is dropped, which is a success.
    async fn store_answer(&self, unsaved: &Arc<Unsaved>) -> Result<(), PortError> {
        let written = self.rewrite(&|record| unsaved.over(record)).await?;
        let asks = match written {
            Some(record) => record.state().notice,
            // Written already, by a write that reported a failure, or not this answer's any more.
            None => self
                .stored()
                .await
                .is_ok_and(|record| record.is(&unsaved.committed) && record.state().notice),
        };
        let mut memory = self.memory();
        // Another task may have stored it meanwhile, and then has reported it.
        let waiting = memory.unsaved.as_ref();
        if !waiting.is_some_and(|waiting| Arc::ptr_eq(waiting, unsaved)) {
            return Ok(());
        }
        memory.unsaved = None;
        let result = unsaved.result();
        match &result {
            AttemptResult::Refused(error) | AttemptResult::Declined(error) => {
                memory.said = Some(error.clone());
            }
            AttemptResult::Refreshed { .. } => memory.said = None,
            _ => {}
        }
        drop(memory);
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

/// Says that nobody is saving any more when its task ends, however it ends.
struct Saving<'a>(&'a AtomicBool);

impl Drop for Saving<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}
