//! One attempt to refresh a grant, from the guard to the answer. `grant.rs` has the order of its
//! steps and why each is where it is; `settle.rs` stores what comes of it.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use engine_provider::Secret;
use tokio::time::Instant;

use crate::{
    GrantError, GrantRecord,
    grant::{Inner, Outcome as Token, lock},
    http::{Commit, Posted},
    ports::{AttemptResult, Awake, Change, LONGEST_HOLD, PortError},
    record::Expected,
    settle::Unsaved,
    standing::Verdict,
    token::Answer,
};

/// How long an attempt waits for the guard: past the longest its holder may keep it.
const GUARD: Duration = Duration::from_secs(LONGEST_HOLD.as_secs() + 20);
/// How long after it was given the guard an attempt may still present the token. A request ends
/// within a minute, and storing its answer has the rest of [`LONGEST_HOLD`].
const LATEST_START: Duration = Duration::from_secs(LONGEST_HOLD.as_secs() / 2);
/// How long an issuer that could not be reached is left alone. Nothing was presented, so nothing
/// is stored and nothing is at stake: this only keeps many callers from dialling at once.
const UNREACHABLE: Duration = Duration::from_secs(10);
/// The least time left before a suspension in which the token is still presented.
const TIME_TO_ANSWER: Duration = Duration::from_secs(10);

/// What an attempt is for.
#[derive(Debug, Clone)]
pub(crate) enum Why {
    /// It is time.
    Due,
    /// The host has started.
    Start,
    /// A server refused this access token.
    Refused(Secret),
}

/// The time an attempt has: what the system gives the process, and what the guard allows.
#[derive(Clone)]
struct Allowed {
    awake: Arc<dyn Awake>,
    guarded_at: Instant,
}

impl Allowed {
    /// Why the token may not go out any more, if it may not.
    fn refuses(&self) -> Option<GrantError> {
        if self
            .awake
            .remaining()
            .is_some_and(|left| left < TIME_TO_ANSWER)
        {
            return Some(GrantError::Suspending);
        }
        (self.guarded_at.elapsed() > LATEST_START).then(|| {
            GrantError::Guard(PortError::new("held too long to present anything under it"))
        })
    }
}

impl Inner {
    /// Refreshes the grant if it is still time to, and says what may be presented now.
    pub(crate) async fn refresh(self: &Arc<Self>, why: Why) -> Token {
        let Some(awake) = self.ports.suspension.hold() else {
            return Err(GrantError::Suspending);
        };
        // The attempt is dropped at the end of the statement, and the guard with it, before the
        // hold is.
        let result = tokio::select! {
            biased;
            result = self.guarded(&why, &awake) => result,
            () = awake.ending() => Err(GrantError::Suspending),
        };
        self.save_later();
        if matches!(result, Err(GrantError::Suspending)) {
            return result;
        }
        match result {
            Err(
                error @ (GrantError::Guard(_)
                | GrantError::Store(_)
                | GrantError::Unreachable(_)
                | GrantError::Replaced),
            ) => self.or_what_is_stored(error, &why).await,
            result => result,
        }
    }

    async fn guarded(self: &Arc<Self>, why: &Why, awake: &Arc<dyn Awake>) -> Token {
        let guard = tokio::time::timeout(GUARD, self.ports.guard.acquire(&self.id)).await;
        let guard = guard
            .unwrap_or_else(|_| Err(PortError::new("another refresh holds the guard")))
            .map_err(GrantError::Guard)?;
        let allowed = Allowed {
            awake: Arc::clone(awake),
            guarded_at: Instant::now(),
        };
        let result = self.under_guard(why, &allowed).await;
        drop(guard);
        result
    }

    async fn under_guard(self: &Arc<Self>, why: &Why, allowed: &Allowed) -> Token {
        self.save_what_was_not().await?;
        let mut record = self.stored().await?;
        if let Why::Refused(refused) = why
            && record.access_token().is_some_and(|token| token.is(refused))
        {
            record = self.mark_refused(refused).await?;
        }
        // Silence is answered with one more try at once. Every later one has a wait before it,
        // which the guard is not held through.
        let mut repeated = false;
        loop {
            let now = self.now();
            match self.judge(&record, now) {
                Verdict::Present {
                    token,
                    refresh: false,
                } => return Ok(token),
                Verdict::Nothing(error) => {
                    let at_start = matches!(why, Why::Start) && !repeated;
                    if !(at_start && record.state().may_try_at_start(now)) {
                        return Err(error);
                    }
                }
                Verdict::Present { .. } | Verdict::Refresh => {}
            }
            let left_alone = self.memory().unreachable_at;
            if left_alone
                .and_then(|since| now.since(since))
                .is_some_and(|passed| passed < UNREACHABLE)
            {
                return Err(GrantError::Unreachable(
                    "not reached a moment ago".to_owned(),
                ));
            }
            let answered = self.present(&record, allowed).await?;
            record = match self.stored().await? {
                next if answered || repeated => return self.as_judged(&next),
                next => next,
            };
            repeated = true;
        }
    }

    /// Presents the refresh token of `record` once and stores what comes of it. Whether the issuer
    /// answered.
    async fn present(
        self: &Arc<Self>,
        record: &GrantRecord,
        allowed: &Allowed,
    ) -> Result<bool, GrantError> {
        let judged = record.expected().ok_or(GrantError::NotRenewable)?;
        if let Some(error) = allowed.refuses() {
            return Err(error);
        }
        let before = record.state().sending.map_or(0, |sending| sending.tries);
        let form = self.endpoint.refresh_form(judged.refresh_token());
        let committed = Arc::new(Mutex::new(None));
        let commit = self.commit(judged, allowed.clone(), Arc::clone(&committed));
        let posted = self.client.post(self.endpoint.url(), form, commit).await;
        let came_at = self.now();
        let reached = !matches!(posted, Posted::Unreachable(_));
        self.memory().unreachable_at = (!reached).then_some(came_at);
        let committed = lock(&committed).take().unwrap_or_else(|| {
            Err(GrantError::Store(PortError::new(
                "the store did not answer in time",
            )))
        });
        let reply = match posted {
            Posted::Unreachable(why) => {
                self.report(before, AttemptResult::Unreachable(why.clone()), false);
                return Err(GrantError::Unreachable(why));
            }
            Posted::Withheld => Err("withheld".to_owned()),
            Posted::NoAnswer(why) => Err(why),
            Posted::Reply(reply) => Ok(reply),
        };
        let committed = committed.inspect_err(|error| {
            self.report(before, AttemptResult::Withheld(error.to_string()), false);
        })?;
        let silent = |why: String| {
            let asks = record.state().notice;
            self.report(before, AttemptResult::NoAnswer(why), asks);
            Ok(false)
        };
        match reply.map(|reply| Answer::read(&reply, came_at)) {
            Err(why) | Ok(Answer::Unreadable(why)) => silent(why),
            Ok(answer) => {
                self.settle(Unsaved::new(committed, answer, came_at, before))
                    .await?;
                Ok(true)
            }
        }
    }

    /// What runs on the connection before the first byte: the record says that the refresh token
    /// is about to go out, or nothing goes out. `committed` is left with the record's new state, or
    /// with the reason.
    ///
    /// It is written only over the record as it was `judged` under the guard. If another process
    /// has presented the token since, or stored an answer, the guard was not one: what was judged
    /// no longer holds, and a second presentation could end the grant.
    fn commit(
        self: &Arc<Self>,
        judged: Expected,
        allowed: Allowed,
        committed: Arc<Mutex<Option<Result<Expected, GrantError>>>>,
    ) -> Commit {
        let inner = Arc::clone(self);
        Box::pin(async move {
            let result = inner.record_presenting(&judged, &allowed).await;
            let agreed = result.is_ok();
            *lock(&committed) = Some(result);
            agreed
        })
    }

    async fn record_presenting(
        &self,
        judged: &Expected,
        allowed: &Allowed,
    ) -> Result<Expected, GrantError> {
        if let Some(error) = allowed.refuses() {
            return Err(error);
        }
        let now = self.now();
        let next = |record: &GrantRecord| record.is_still(judged).then(|| record.presenting(now));
        let written = self.rewrite(&next).await.map_err(GrantError::Store)?;
        written
            .and_then(|record| record.expected())
            .ok_or(GrantError::Replaced)
    }

    /// Stores that a server refused the access token `refused`, if it is still the one stored.
    async fn mark_refused(&self, refused: &Secret) -> Result<GrantRecord, GrantError> {
        let next = |record: &GrantRecord| {
            let stored = record.access_token();
            stored
                .is_some_and(|token| token.is(refused))
                .then(|| record.access_refused())
        };
        self.rewrite(&next).await.map_err(GrantError::Store)?;
        self.stored().await
    }

    /// Replaces the record with what `next` makes of it, if that is anything. The new record, or
    /// `None` when the stored one stays.
    pub(crate) async fn rewrite(
        &self,
        next: &(dyn Fn(&GrantRecord) -> Option<GrantRecord> + Send + Sync),
    ) -> Result<Option<GrantRecord>, PortError> {
        let written = Mutex::new(None);
        let decide = |stored: Option<&[u8]>| {
            let record = stored
                .and_then(|bytes| GrantRecord::read(bytes).ok())
                .and_then(|record| next(&record));
            let change = record
                .as_ref()
                .map_or(Change::Keep, |record| Change::Write(record.to_bytes()));
            *lock(&written) = record;
            change
        };
        self.ports.store.replace(&self.id, &decide).await?;
        Ok(lock(&written).take())
    }

    /// The access token of `record`, or why there is none. A refresh that is due again is the next
    /// caller's to begin.
    fn as_judged(&self, record: &GrantRecord) -> Token {
        let now = self.now();
        match self.judge(record, now) {
            Verdict::Present { token, .. } => Ok(token),
            Verdict::Refresh => Err(GrantError::Waiting { until: now }),
            Verdict::Nothing(error) => Err(error),
        }
    }

    /// The access token stored now, if it works and is not the one a server refused, or else
    /// `error`. A record that is gone or not to be used is the better reason.
    async fn or_what_is_stored(&self, error: GrantError, why: &Why) -> Token {
        let record = self.stored().await?;
        match (self.judge(&record, self.now()), why) {
            (Verdict::Present { token, .. }, Why::Refused(refused)) if token.is(refused) => {
                Err(error)
            }
            (Verdict::Present { token, .. }, _) => Ok(token),
            // What another process stored meanwhile says when to come back.
            (Verdict::Nothing(better), _) if matches!(error, GrantError::Replaced) => Err(better),
            _ => Err(error),
        }
    }
}
