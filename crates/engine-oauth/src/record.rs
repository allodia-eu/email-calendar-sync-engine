//! The stored record of one sign-in, format version 1.
//!
//! One JSON object in UTF-8, **always replaced whole**. It holds the refresh token, the access
//! token and everything the refresh schedule goes by, beside a document of the host's own that is
//! carried and never read. Times are integers, in seconds since 1970. The members, how each is
//! read, and what a writer must keep are in `docs/agent-guidance/oauth.md`, "The record".

use engine_provider::Secret;
use serde_json::{Map, Value};

use crate::{
    AccessToken, Timestamp,
    clock::MAX_INTEGER,
    schedule::{Access, Outcome, Refusals, Sending, State},
    strict_json,
    token::TokenSet,
};

/// The format this release writes, and the highest it reads.
const VERSION: u64 = 1;

/// One stored sign-in.
///
/// The members this release does not know are kept as they are, so a later release loses nothing
/// when an earlier one writes in between.
#[derive(Clone, PartialEq)]
pub struct GrantRecord(Map<String, Value>);

/// Why stored bytes are not a record this release may use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RecordError {
    /// A newer release wrote it. Nothing in it may be presented, it is not replaced, and no older
    /// copy stands in for it: that could hold a refresh token already spent.
    #[error("a newer release stored this sign-in")]
    Newer,
    /// Nothing can be read from it. A new sign-in may replace it.
    #[error("the stored sign-in cannot be read")]
    Unreadable,
}

/// Which stored sign-in a request is for, holding which refresh token, in which state.
#[derive(Clone)]
pub(crate) struct Expected {
    generation: u64,
    refresh_token: Secret,
    state: State,
}

impl Expected {
    pub(crate) fn refresh_token(&self) -> &Secret {
        &self.refresh_token
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    /// What is stored once an answer without an access token has been: `outcome` came at `now`,
    /// with the next `refresh_token` if it brought one.
    pub(crate) fn answered(
        &self,
        refresh_token: Option<&Secret>,
        outcome: Outcome,
        now: Timestamp,
    ) -> Self {
        Self {
            generation: self.generation,
            refresh_token: refresh_token.unwrap_or(&self.refresh_token).clone(),
            state: self.state.answered(now, outcome),
        }
    }
}

impl GrantRecord {
    /// Reads stored `bytes`.
    ///
    /// # Errors
    ///
    /// [`RecordError::Newer`] for a record of a later format, whatever else is wrong with it, and
    /// [`RecordError::Unreadable`] for anything outside this one.
    pub fn read(bytes: &[u8]) -> Result<Self, RecordError> {
        let Ok(Value::Object(members)) = serde_json::from_slice(bytes) else {
            return Err(RecordError::Unreadable);
        };
        // First: what a later version allows is not known here.
        match integer(&members, "v") {
            Some(VERSION) => {}
            Some(version) if version > VERSION => return Err(RecordError::Newer),
            _ => return Err(RecordError::Unreadable),
        }
        if strict_json::repeats_a_name(bytes) || !well_formed(&members) {
            return Err(RecordError::Unreadable);
        }
        Ok(Self(members))
    }

    /// The first record of a sign-in: a grant's `refresh_token`, or `None` for a credential that
    /// is none (a password, an API key), and the host's own `host_data`.
    pub fn new(refresh_token: Option<&Secret>, host_data: Option<&str>) -> Self {
        let mut record = Self(Map::new());
        record.set("v", Some(VERSION.into()));
        record.set("generation", Some(1.into()));
        record.set_refresh_token(refresh_token);
        record.set("host_data", host_data.map(Value::from));
        record
    }

    /// The bytes to store.
    pub fn to_bytes(&self) -> Vec<u8> {
        Value::Object(self.0.clone()).to_string().into_bytes()
    }

    /// Which sign-in this is: raised each time a person signs in again.
    pub fn generation(&self) -> u64 {
        integer(&self.0, "generation").unwrap_or(1)
    }

    /// The host's own document, as the host wrote it.
    pub fn host_data(&self) -> Option<&str> {
        text(&self.0, "host_data")
    }

    /// This record with another `host_data`, and everything else as it is.
    #[must_use]
    pub fn with_host_data(mut self, host_data: Option<&str>) -> Self {
        self.set("host_data", host_data.map(Value::from));
        self
    }

    /// The record of a new sign-in over this one: its tokens, the next generation, and nothing
    /// that described the last. `host_data` stays where the new sign-in brings none.
    pub(crate) fn signed_in_again(&self, tokens: &TokenSet, host_data: Option<&str>) -> Self {
        let mut next = Self::signed_in(tokens, host_data.or(self.host_data()));
        let generation = self.generation().saturating_add(1).min(MAX_INTEGER);
        next.set("generation", Some(generation.into()));
        next
    }

    /// The record of a first sign-in.
    pub(crate) fn signed_in(tokens: &TokenSet, host_data: Option<&str>) -> Self {
        let mut record = Self::new(tokens.refresh_token(), host_data);
        record.set_access(Some(tokens));
        record
    }

    /// The access token as stored, whether or not it still works.
    pub(crate) fn access_token(&self) -> Option<AccessToken> {
        let access = self.state().access?;
        let token = text(&self.0, "access_token")?;
        Some(AccessToken::new(Secret::new(token), access.expires_at))
    }

    /// What a request made with this record now has to find stored when its answer comes.
    pub(crate) fn expected(&self) -> Option<Expected> {
        Some(Expected {
            generation: self.generation(),
            refresh_token: text(&self.0, "refresh_token").map(Secret::new)?,
            state: self.state(),
        })
    }

    /// Whether this is the sign-in `expected` names, with the same refresh token.
    pub(crate) fn is(&self, expected: &Expected) -> bool {
        self.generation() == expected.generation
            && text(&self.0, "refresh_token") == Some(expected.refresh_token.expose())
    }

    /// Whether, besides, nobody has presented that token or stored an answer since.
    pub(crate) fn is_still(&self, expected: &Expected) -> bool {
        self.is(expected) && self.state().is_still(&expected.state)
    }

    /// The members the schedule goes by.
    pub(crate) fn state(&self) -> State {
        let time = |name: &str| integer(&self.0, name).map(Timestamp::from_unix);
        let flag = |name: &str| self.0.get(name) == Some(&Value::Bool(true));
        let nested = |name: &str| self.0.get(name).and_then(Value::as_object);
        let within = |object: &Map<String, Value>, name: &str| {
            Timestamp::from_unix(integer(object, name).unwrap_or_default())
        };
        State {
            access: time("obtained_at")
                .zip(time("expires_at"))
                .map(|(obtained_at, expires_at)| Access {
                    obtained_at,
                    expires_at,
                    refused: flag("access_refused"),
                }),
            sending: nested("sending").map(|sending| Sending {
                tries: integer(sending, "tries").unwrap_or(1),
                last: within(sending, "last"),
            }),
            refusals: nested("refusals").map(|refusals| Refusals {
                count: integer(refusals, "count").unwrap_or(1),
                first: within(refusals, "first"),
                last: within(refusals, "last"),
            }),
            recovered_at: time("recovered_at"),
            not_before: time("not_before"),
            failing_since: time("failing_since"),
            notice: flag("notice"),
        }
    }

    /// This record with the refresh token about to go out at `now`.
    pub(crate) fn presenting(&self, now: Timestamp) -> Self {
        self.with_state(self.state().presenting(now))
    }

    /// This record with its access token refused by a server.
    pub(crate) fn access_refused(&self) -> Self {
        let mut state = self.state();
        if let Some(access) = &mut state.access {
            access.refused = true;
        }
        self.with_state(state)
    }

    /// This record after a refresh that brought `tokens` at `now`.
    pub(crate) fn refreshed(&self, tokens: &TokenSet, now: Timestamp) -> Self {
        let mut next = self.with_refresh_token(tokens.refresh_token());
        next.set("notice", None);
        next.set_access(Some(tokens));
        let access = next.state().access;
        next.with_state(self.state().answered(now, Outcome::Granted(access)))
    }

    /// This record after a refresh whose answer gave only the next `refresh_token`.
    pub(crate) fn rotated(&self, refresh_token: &Secret, now: Timestamp) -> Self {
        let mut next = self.with_refresh_token(Some(refresh_token));
        next.set_access(None);
        next.with_state(self.state().answered(now, Outcome::Granted(None)))
    }

    /// This record after an answer that brought no token.
    pub(crate) fn answered(&self, outcome: Outcome, now: Timestamp) -> Self {
        self.with_state(self.state().answered(now, outcome))
    }

    /// This record with the refresh token an answer brought. Another one drops every member that
    /// described the last; none, or the same, keeps them.
    fn with_refresh_token(&self, refresh_token: Option<&Secret>) -> Self {
        let stored = text(&self.0, "refresh_token");
        match refresh_token {
            Some(token) if Some(token.expose()) != stored => {
                let mut next = Self::new(Some(token), self.host_data());
                next.set("generation", Some(self.generation().into()));
                next
            }
            _ => self.clone(),
        }
    }

    fn set_refresh_token(&mut self, token: Option<&Secret>) {
        self.set("refresh_token", token.map(|token| token.expose().into()));
    }

    fn set_access(&mut self, tokens: Option<&TokenSet>) {
        let time = |time: fn(&TokenSet) -> Timestamp| tokens.map(|it| time(it).as_unix().into());
        self.set("obtained_at", time(TokenSet::obtained_at));
        self.set("expires_at", time(TokenSet::expires_at));
        let token = tokens.map(|tokens| tokens.access_token().expose().into());
        self.set("access_token", token);
        self.set("access_refused", None);
    }

    /// Writes the members of `state` that differ from the stored ones, and leaves the rest byte for
    /// byte, with whatever a later release put inside them.
    fn with_state(&self, state: State) -> Self {
        let mut next = self.clone();
        let stored = self.state();
        let time = |time: Option<Timestamp>| time.map(|time| time.as_unix().into());
        let flag = |on: bool| on.then_some(Value::Bool(true));
        let count = |count: u64| count.min(MAX_INTEGER);
        let refused = |state: &State| state.access.is_some_and(|access| access.refused);
        if refused(&state) != refused(&stored) {
            next.set("access_refused", flag(refused(&state)));
        }
        if state.sending != stored.sending {
            let sending = state.sending.map(|sending| {
                serde_json::json!({ "tries": count(sending.tries), "last": sending.last.as_unix() })
            });
            next.set("sending", sending);
        }
        if state.refusals != stored.refusals {
            let refusals = state.refusals.map(|refusals| {
                serde_json::json!({
                    "count": count(refusals.count),
                    "first": refusals.first.as_unix(),
                    "last": refusals.last.as_unix(),
                })
            });
            next.set("refusals", refusals);
        }
        next.set("recovered_at", time(state.recovered_at));
        next.set("not_before", time(state.not_before));
        next.set("failing_since", time(state.failing_since));
        if state.notice != stored.notice {
            next.set("notice", flag(state.notice));
        }
        next
    }

    fn set(&mut self, name: &str, value: Option<Value>) {
        match value {
            Some(value) => self.0.insert(name.to_owned(), value),
            None => self.0.remove(name),
        };
    }
}

impl core::fmt::Debug for GrantRecord {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("GrantRecord")
            .field("generation", &self.generation())
            .field("state", &self.state())
            .finish_non_exhaustive()
    }
}

/// Whether every member this release knows has a value the format allows it.
fn well_formed(record: &Map<String, Value>) -> bool {
    let absent = |name: &str| record.get(name).is_none_or(Value::is_null);
    let token = |name: &str| absent(name) || text(record, name).is_some_and(|it| !it.is_empty());
    let flag = |name: &str| absent(name) || record[name].is_boolean();
    let tally = |name: &str, count: &str, times: &[&str]| {
        absent(name)
            || record[name].as_object().is_some_and(|it| {
                integer(it, count).is_some_and(|count| count >= 1)
                    && times.iter().all(|time| integer(it, time).is_some())
            })
    };
    integer(record, "generation").is_some_and(|generation| generation >= 1)
        && token("refresh_token")
        && token("access_token")
        && (absent("host_data") || text(record, "host_data").is_some())
        // These two describe the access token, and a refresh is timed by them.
        && ["obtained_at", "expires_at"]
            .into_iter()
            .all(|name| absent(name) == absent("access_token"))
        && [
            "obtained_at",
            "expires_at",
            "recovered_at",
            "not_before",
            "failing_since",
        ]
        .into_iter()
        .all(|name| absent(name) || integer(record, name).is_some())
        && flag("access_refused")
        && flag("notice")
        && tally("sending", "tries", &["last"])
        && tally("refusals", "count", &["first", "last"])
}

fn text<'a>(record: &'a Map<String, Value>, name: &str) -> Option<&'a str> {
    record.get(name)?.as_str()
}

fn integer(record: &Map<String, Value>, name: &str) -> Option<u64> {
    record
        .get(name)?
        .as_u64()
        .filter(|value| *value <= MAX_INTEGER)
}

#[cfg(test)]
#[path = "record_tests.rs"]
mod tests;
