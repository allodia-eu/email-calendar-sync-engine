//! One attempt to refresh a grant, from the guard to the stored answer. `grant.rs` has the order of
//! its steps and why each is where it is.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use engine_provider::Secret;

use crate::{
    GrantError, GrantRecord, IssuerError, Timestamp,
    grant::{Inner, Outcome as Token, lock},
    http::{Commit, Posted},
    ports::{AttemptResult, Change, PortError, RefreshEvent},
    record::Expected,
    schedule::Outcome,
    standing::Verdict,
    token::Answer,
};

/// How long an attempt waits for the guard: longer than its holder needs for two requests that
/// both run into their limit.
const GUARD: Duration = Duration::from_secs(150);
/// How long an issuer that could not be reached is left alone. Nothing was presented, so nothing
/// is stored and nothing is at stake: this only keeps many callers from dialling at once.
const UNREACHABLE: Duration = Duration::from_secs(10);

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

/// An answer the store did not take, and what it was the answer to.
///
/// It may hold the only copy of the next refresh token, so it is kept until the store takes it or
/// the record is another's.
#[derive(Clone)]
pub(crate) struct Unsaved {
    expected: Expected,
    answer: Answer,
    came_at: Timestamp,
}

impl Inner {
    /// Refreshes the grant if it is still time to, and says what may be presented now.
    pub(crate) async fn refresh(self: &Arc<Self>, why: Why) -> Token {
        let _hold = self.ports.suspension.hold();
        let guard = tokio::time::timeout(GUARD, self.ports.guard.acquire(&self.id)).await;
        let result = match guard {
            Ok(Ok(guard)) => {
                let result = self.under_guard(&why).await;
                drop(guard);
                result
            }
            Ok(Err(error)) => Err(GrantError::Guard(error)),
            Err(_) => Err(GrantError::Guard(PortError::new(
                "another refresh holds the guard",
            ))),
        };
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

    async fn under_guard(self: &Arc<Self>, why: &Why) -> Token {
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
            let answered = self.present(&record).await?;
            record = match self.stored().await? {
                next if answered || repeated => return self.as_judged(&next),
                next => next,
            };
            repeated = true;
        }
    }

    /// Presents the refresh token of `record` once and stores what comes of it. Whether the issuer
    /// answered.
    async fn present(self: &Arc<Self>, record: &GrantRecord) -> Result<bool, GrantError> {
        let expected = record.expected().ok_or(GrantError::NotRenewable)?;
        let before = record.state().sending.map_or(0, |sending| sending.tries);
        let withheld = Arc::new(Mutex::new(None));
        let form = self.endpoint.refresh_form(expected.refresh_token());
        let commit = self.commit(expected.clone(), Arc::clone(&withheld));
        let posted = self.client.post(self.endpoint.url(), form, commit).await;
        let came_at = self.now();
        let reached = !matches!(posted, Posted::Unreachable(_));
        self.memory().unreachable_at = (!reached).then_some(came_at);
        let (answer, result) = match posted {
            Posted::Unreachable(why) => {
                self.report(before, AttemptResult::Unreachable(why.clone()), false);
                return Err(GrantError::Unreachable(why));
            }
            Posted::Withheld => {
                let error = lock(&withheld).take().unwrap_or_else(|| {
                    GrantError::Store(PortError::new("the store did not answer in time"))
                });
                return Err(error);
            }
            Posted::NoAnswer(why) => (None, AttemptResult::NoAnswer(why)),
            Posted::Reply(reply) => match Answer::read(&reply, came_at) {
                Answer::Unreadable(why) => (None, AttemptResult::NoAnswer(why)),
                answer => {
                    let result = result_of(&answer);
                    (Some(answer), result)
                }
            },
        };
        let said = match &result {
            AttemptResult::Refused(error) | AttemptResult::Declined(error) => Some(error.clone()),
            _ => None,
        };
        if said.is_some() || result == AttemptResult::Refreshed {
            self.memory().said = said;
        }
        let answered = answer.is_some();
        let asks = match answer {
            Some(answer) => {
                self.settle(Unsaved {
                    expected,
                    answer,
                    came_at,
                })
                .await?
            }
            None => record.state().notice,
        };
        self.report(before, result, asks);
        Ok(answered)
    }

    /// What runs on the connection before the first byte: the record says that `expected`'s refresh
    /// token is about to go out, or nothing goes out. The reason for that is left in `withheld`.
    fn commit(
        self: &Arc<Self>,
        expected: Expected,
        withheld: Arc<Mutex<Option<GrantError>>>,
    ) -> Commit {
        let inner = Arc::clone(self);
        Box::pin(async move {
            let now = inner.now();
            let stored = inner
                .rewrite(&expected, &|record| record.presenting(now))
                .await;
            let error = match stored {
                Ok(Some(_)) => return true,
                Ok(None) => GrantError::Replaced,
                Err(error) => GrantError::Store(error),
            };
            *lock(&withheld) = Some(error);
            false
        })
    }

    /// Stores an answer over the record it is the answer for. Whether a person is now asked.
    ///
    /// An answer the store does not take is kept in memory: a refresh token that was replaced is
    /// gone at the issuer, whether or not its successor could be written down.
    async fn settle(&self, unsaved: Unsaved) -> Result<bool, GrantError> {
        let now = unsaved.came_at;
        let settled = self
            .rewrite(&unsaved.expected, &|record| match &unsaved.answer {
                Answer::Tokens(tokens) => record.refreshed(tokens, now),
                Answer::RefreshTokenOnly(token) => record.rotated(token, now),
                Answer::Refused(_) => record.answered(Outcome::Refused, now),
                Answer::Throttled(wait) => record.answered(Outcome::Throttled(*wait), now),
                Answer::Temporary(_) => record.answered(Outcome::Temporary, now),
                Answer::Declined(_) => record.answered(Outcome::Declined, now),
                Answer::Unreadable(_) => record.clone(),
            })
            .await;
        match settled {
            Ok(Some(record)) => Ok(record.state().notice),
            // Signed out, signed in again, or an earlier write that did land after all.
            Ok(None) => Ok(false),
            Err(error) => {
                self.memory().unsaved = Some(unsaved);
                Err(GrantError::Store(error))
            }
        }
    }

    /// Stores the answer an earlier attempt could not. Until that works nothing is presented: the
    /// token in the record is the one that answer replaced.
    async fn save_what_was_not(&self) -> Result<(), GrantError> {
        let unsaved = self.memory().unsaved.take();
        match unsaved {
            Some(unsaved) => self.settle(unsaved).await.map(drop),
            None => Ok(()),
        }
    }

    /// Stores that a server refused the access token `refused`, if it is still the one stored.
    async fn mark_refused(&self, refused: &Secret) -> Result<GrantRecord, GrantError> {
        let decide = |stored: Option<&[u8]>| match stored.map(GrantRecord::read) {
            Some(Ok(record)) if record.access_token().is_some_and(|token| token.is(refused)) => {
                Change::Write(record.access_refused().to_bytes())
            }
            _ => Change::Keep,
        };
        let marked = self.ports.store.replace(&self.id, &decide).await;
        marked.map_err(GrantError::Store)?;
        self.stored().await
    }

    /// Replaces the record with what `next` makes of it, if it is still the one `expected` names.
    /// The new record, or `None` when it is not.
    async fn rewrite(
        &self,
        expected: &Expected,
        next: &(dyn Fn(&GrantRecord) -> GrantRecord + Send + Sync),
    ) -> Result<Option<GrantRecord>, PortError> {
        let written = Mutex::new(None);
        let decide = |stored: Option<&[u8]>| {
            let record = stored
                .and_then(|bytes| GrantRecord::read(bytes).ok())
                .filter(|record| record.is(expected))
                .map(|record| next(&record));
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
        let Verdict::Present { token, .. } = self.judge(&record, self.now()) else {
            return Err(error);
        };
        match why {
            Why::Refused(refused) if token.is(refused) => Err(error),
            _ => Ok(token),
        }
    }

    fn report(&self, unanswered_before: u64, result: AttemptResult, asks_to_sign_in: bool) {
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

fn result_of(answer: &Answer) -> AttemptResult {
    let declined = |error: &IssuerError| AttemptResult::Declined(error.clone());
    match answer {
        Answer::Tokens(_) => AttemptResult::Refreshed,
        Answer::RefreshTokenOnly(_) => {
            AttemptResult::NoAnswer("a success without an access token".to_owned())
        }
        Answer::Refused(error) => AttemptResult::Refused(error.clone()),
        Answer::Throttled(_) => AttemptResult::Throttled,
        Answer::Temporary(error) | Answer::Declined(error) => declined(error),
        Answer::Unreadable(why) => AttemptResult::NoAnswer(why.clone()),
    }
}
