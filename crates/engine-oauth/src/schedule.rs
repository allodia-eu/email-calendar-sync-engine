//! When a grant is refreshed, how long to wait after each kind of answer, and when a person is
//! asked to sign in again. No I/O: a state, a time and an answer in, a state or a time out.
//!
//! Three things shape every rule.
//!
//! - **An unanswered request may have spent its refresh token.** Whatever the issuer, the same
//!   token is presented again, soon at first: an issuer that forgives a repeat does so for a short
//!   while only, and one that does not has already ended the grant.
//! - **A refusal is no proof.** Issuers refuse a token and take it later. A person is asked only
//!   after three refusals over an hour, and not while the access token still works.
//! - **The clock may have been changed.** A stored time that lies in the future ends its wait
//!   instead of stretching it, so no clock can park a grant.

use std::time::Duration;

use crate::Timestamp;

const fn seconds(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

/// The waits after a request that got no answer, by how many have; [`UNANSWERED_LATER`] after
/// those.
const UNANSWERED: [Duration; 6] = [
    seconds(0),
    seconds(5),
    seconds(15),
    seconds(30),
    seconds(60),
    seconds(300),
];
const UNANSWERED_LATER: Duration = seconds(15 * 60);
/// The wait after a first refusal, and after each one more.
const REFUSED_ONCE: Duration = seconds(60);
const REFUSED_AGAIN: Duration = seconds(600);
/// Refusals it takes before a person is asked, and how far the last is from the first.
const REFUSALS: u64 = 3;
const REFUSED_OVER: Duration = HOUR;
/// How long an issuer that answers with other errors is given before a person is told.
const FAILING_OVER: Duration = seconds(24 * 3600);
/// The waits after an error the issuer calls temporary, and after any other.
const TEMPORARY: Duration = seconds(60);
const DECLINED: Duration = seconds(600);
/// The wait after a throttle that named none.
const THROTTLED: Duration = seconds(60);
/// The wait after an answer that brought a refresh token and no access token.
const INCOMPLETE: Duration = seconds(5);
/// How long nobody refreshes after a recovery, or after a token that a server refused at once: a
/// stray copy of the last request may still reach the issuer.
const PAUSE: Duration = seconds(120);
/// While a person is being asked, the grant is still tried this often.
const ASKING: Duration = HOUR;
/// The longest an issuer's `Retry-After` is obeyed.
const HOUR: Duration = seconds(3600);
/// How long a count of refusals, or a run of errors, stands without another. A host that refreshes
/// with code of its own leaves both as they were, and one new refusal must not complete a count
/// from another month.
const FORGOTTEN: Duration = seconds(7 * 24 * 3600);

/// The life of the stored access token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Access {
    pub(crate) obtained_at: Timestamp,
    pub(crate) expires_at: Timestamp,
    /// A server refused it before it expired.
    pub(crate) refused: bool,
}

/// Requests that presented the refresh token and have no readable answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Sending {
    pub(crate) tries: u64,
    pub(crate) last: Timestamp,
}

/// Refusals of the grant since it last worked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Refusals {
    pub(crate) count: u64,
    pub(crate) first: Timestamp,
    pub(crate) last: Timestamp,
}

/// Everything the schedule goes by. It is part of the stored record, so a wait outlives the
/// process that began it and holds for every process that shares the grant.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct State {
    pub(crate) access: Option<Access>,
    pub(crate) sending: Option<Sending>,
    pub(crate) refusals: Option<Refusals>,
    pub(crate) recovered_at: Option<Timestamp>,
    pub(crate) not_before: Option<Timestamp>,
    pub(crate) failing_since: Option<Timestamp>,
    pub(crate) notice: bool,
}

/// An answer, reduced to what the schedule needs of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Tokens, or the next refresh token alone.
    Granted(Option<Access>),
    /// The issuer refused the grant.
    Refused,
    /// It asked to be left alone, for this long if it said.
    Throttled(Option<Duration>),
    /// An error it calls temporary.
    Temporary,
    /// Any other error.
    Declined,
}

/// When the `wait` that began at `since` is over: now, for one that began in the future.
fn end(now: Timestamp, since: Timestamp, wait: Duration) -> Timestamp {
    match now.since(since) {
        Some(passed) if passed < wait => since.after(wait),
        _ => now,
    }
}

/// Whether `since` is more than `age` ago.
fn older(now: Timestamp, since: Timestamp, age: Duration) -> bool {
    now.since(since).is_some_and(|passed| passed > age)
}

impl State {
    /// The state as it reads at `now`: without what has been forgotten or cannot hold.
    fn at(mut self, now: Timestamp) -> Self {
        self.refusals = self
            .refusals
            .filter(|refusals| !older(now, refusals.last, FORGOTTEN));
        self.failing_since = self
            .failing_since
            .filter(|since| self.notice || !older(now, *since, FORGOTTEN));
        self.not_before = self
            .not_before
            .filter(|until| until.since(now).is_some_and(|ahead| ahead <= HOUR));
        self
    }

    /// Whether this is `judged`, but for a server having refused the access token since: no other
    /// process has presented the refresh token or stored an answer.
    pub(crate) fn is_still(&self, judged: &Self) -> bool {
        let unrefused = |mut state: Self| {
            if let Some(access) = &mut state.access {
                access.refused = false;
            }
            state
        };
        unrefused(*self) == unrefused(*judged)
    }

    /// Whether the stored access token can be presented at `now`. One issued in the future was
    /// dated by another clock, so its expiry says nothing either.
    pub(crate) fn access_works(&self, now: Timestamp) -> bool {
        self.access.is_some_and(|access| {
            !access.refused && access.obtained_at <= now && now < access.expires_at
        })
    }

    /// When the grant may next be refreshed: `now` if it may be already.
    pub(crate) fn due(&self, now: Timestamp) -> Timestamp {
        let state = self.at(now);
        let refused = state.refusals.map(|refusals| refusals.last);
        let mut due = if state.notice {
            // An hour after whichever came last. An issuer's other errors leave only the moment
            // they asked to be left alone until.
            [state.sending.map(|sending| sending.last), refused]
                .into_iter()
                .chain([self.not_before.filter(|until| *until <= now)])
                .flatten()
                .map(|since| end(now, since, ASKING))
                .max()
                .unwrap_or(now)
        } else if let Some(sending) = state.sending {
            end(now, sending.last, unanswered(sending.tries))
        } else if let Some(refusals) = state.refusals {
            let wait = if refusals.count == 1 {
                REFUSED_ONCE
            } else {
                REFUSED_AGAIN
            };
            end(now, refusals.last, wait)
        } else {
            state.access.map_or(now, |access| routine(now, access))
        };
        // After a recovery nobody refreshes for a while; a request already unanswered since has a
        // schedule of its own.
        if let (Some(recovered), None) = (state.recovered_at, state.sending) {
            due = due.max(end(now, recovered, PAUSE));
        }
        state.not_before.map_or(due, |until| due.max(until))
    }

    /// Whether a host's start may try now although [`due`](Self::due) says later: only the wait of
    /// a person being asked is cut short, never one the issuer asked for.
    pub(crate) fn may_try_at_start(&self, now: Timestamp) -> bool {
        self.notice && self.at(now).not_before.is_none()
    }

    /// The state to store before the refresh token goes out at `now`.
    pub(crate) fn presenting(mut self, now: Timestamp) -> Self {
        let tries = self.sending.map_or(0, |sending| sending.tries);
        self.sending = Some(Sending {
            tries: tries.saturating_add(1),
            last: now,
        });
        self
    }

    /// The state after `outcome`, which came at `now`.
    pub(crate) fn answered(self, now: Timestamp, outcome: Outcome) -> Self {
        // An earlier request is still unanswered: this answer does not say what became of it.
        let unanswered_before = self.sending.is_some_and(|sending| sending.tries > 1);
        let mut next = self.at(now);
        next.not_before = None;
        if let Outcome::Granted(access) = outcome {
            return Self {
                access,
                recovered_at: unanswered_before.then_some(now),
                not_before: access.is_none().then(|| now.after(INCOMPLETE)),
                ..Self::default()
            };
        }
        if !unanswered_before {
            next.sending = None;
        }
        match outcome {
            Outcome::Granted(_) => {}
            Outcome::Refused => {
                next.refusals = Some(one_more(next.refusals, now));
                next.failing_since = None;
            }
            Outcome::Throttled(wait) => {
                let wait = wait.unwrap_or(THROTTLED).clamp(seconds(1), HOUR);
                next.not_before = Some(now.after(wait));
            }
            Outcome::Temporary | Outcome::Declined => {
                let wait = if outcome == Outcome::Temporary {
                    TEMPORARY
                } else {
                    DECLINED
                };
                next.not_before = Some(now.after(wait));
                let since = next.failing_since.filter(|since| *since <= now);
                next.failing_since = Some(since.unwrap_or(now));
            }
        }
        next.notice = next.notice || (!next.access_works(now) && next.is_conclusive(now));
        next
    }

    /// Whether the answers so far are enough to ask a person.
    fn is_conclusive(&self, now: Timestamp) -> bool {
        self.refused_for_good()
            || self
                .failing_since
                .and_then(|since| now.since(since))
                .is_some_and(|run| run >= FAILING_OVER)
    }

    /// Whether the issuer refused the grant often enough, over long enough.
    pub(crate) fn refused_for_good(&self) -> bool {
        self.refusals.is_some_and(|refusals| {
            let over = refusals.last.since(refusals.first);
            refusals.count >= REFUSALS && over.is_some_and(|over| over >= REFUSED_OVER)
        })
    }
}

/// The wait after `tries` requests without an answer.
fn unanswered(tries: u64) -> Duration {
    usize::try_from(tries.saturating_sub(1))
        .ok()
        .and_then(|index| UNANSWERED.get(index))
        .copied()
        .unwrap_or(UNANSWERED_LATER)
}

/// When a grant in good order is refreshed: in the last quarter of its access token's life, and
/// for a token a server refused, once it is past being new.
fn routine(now: Timestamp, access: Access) -> Timestamp {
    if access.refused {
        return end(now, access.obtained_at, PAUSE);
    }
    let life = access
        .expires_at
        .since(access.obtained_at)
        .unwrap_or_default();
    end(now, access.obtained_at, life * 3 / 4)
}

/// `refusals` and one more at `now`. A first one in the future was dated by a clock that has since
/// been put back, so the hour starts again and the count stays.
fn one_more(refusals: Option<Refusals>, now: Timestamp) -> Refusals {
    let (count, first) = match refusals {
        Some(refusals) if refusals.first <= now => (refusals.count, refusals.first),
        Some(refusals) => (refusals.count, now),
        None => (0, now),
    };
    Refusals {
        count: count.saturating_add(1),
        first,
        last: now,
    }
}

#[cfg(test)]
#[path = "schedule_tests.rs"]
mod tests;
