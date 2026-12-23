//! Sending one group of a batch: whole, or, under a guard, its bytes first and then an
//! `Email/import` that carries `ifInState` (RFC 8621 §4.8).
//!
//! The bytes go ahead in a request of their own because a server compares the state when the
//! import starts, not when its messages are stored (STALWART-18 in `spec-deviations.md`): the
//! guarded request carries blob ids alone, so it reaches the server at once and runs shortly.

use engine_core::{error::FailureClass, sync::SyncState};
use engine_provider::{ProviderError, import::not_sent};
use serde_json::Value;

use super::{
    Stored, copy, failure,
    wire::{self, Blob, Entry, Read},
};
use crate::{
    error::JmapError, executor::Executor, mutate::new_state, session_accounts::JmapAccountId,
};

/// What the next `Email/import` of a batch is guarded by.
#[derive(Debug)]
pub(crate) enum Guard {
    /// Nothing: the batch asked for no guard.
    Off,
    /// The state the account's mail must be in.
    Held(SyncState),
    /// The server refused an import because the account had left the state.
    Moved,
    /// An import may have been made, and no answer named the state it left.
    Lost,
}

impl Guard {
    /// The state a host guards its next batch with.
    pub(crate) fn into_next(self) -> Option<SyncState> {
        match self {
            Self::Held(state) => Some(state),
            Self::Off | Self::Moved | Self::Lost => None,
        }
    }

    /// The answer of a message not sent because `ending` ended its batch.
    pub(crate) fn not_sent(&self, ending: &ProviderError) -> ProviderError {
        match self {
            Self::Moved => ProviderError::conflict("not sent: the account had changed"),
            Self::Off | Self::Held(_) | Self::Lost => not_sent(ending),
        }
    }

    /// What `import`, the answer to a call this guarded, leaves to guard the next call with, and
    /// the failure that ends the batch where nothing is left.
    fn after(&mut self, import: Result<&Value, JmapError>, read: &Read) -> Option<ProviderError> {
        let unread = || ProviderError::needs_confirmation("the import left no state to go on from");
        *self = match import {
            Ok(result) => {
                let mut answers = read
                    .answers
                    .iter()
                    .filter_map(|answer| answer.as_ref().err());
                match new_state(result) {
                    Some(state) if !answers.any(ProviderError::requires_confirmation) => {
                        Self::Held(state)
                    }
                    _ => Self::Lost,
                }
            }
            Err(JmapError::Method { error_type, .. }) if error_type == "stateMismatch" => {
                Self::Moved
            }
            Err(error) if error.may_have_been_applied() => Self::Lost,
            // Refused for another reason, so the account is where it was.
            Err(_) => return None,
        };
        match self {
            Self::Moved => Some(ProviderError::conflict("the account had changed")),
            Self::Lost => Some(unread()),
            Self::Off | Self::Held(_) => None,
        }
    }
}

/// Sends `group` and reads what became of each of its messages, in order. An error is a request
/// that failed whole, and with it every message of the group.
pub(crate) async fn send(
    executor: &dyn Executor,
    account: &JmapAccountId,
    group: &[Entry<'_>],
    guard: &mut Guard,
) -> Result<Read, JmapError> {
    let Guard::Held(state) = &*guard else {
        let built = wire::build(account, group, None);
        let response = executor.execute(&built.request).await?;
        return Ok(wire::read(&built, &response, group));
    };
    let (uploaded, throttled) = match upload(executor, account, group).await {
        Ok(uploaded) => uploaded,
        Err(error) if error.refuses_request_size() => return Err(error),
        // Whatever became of the bytes, no message was stored and the guard stands.
        Err(error) => {
            let failed = failure(error, Stored::Never);
            return Ok(Read {
                answers: group.iter().map(|_| Err(copy(&failed))).collect(),
                ending: Some(failed),
            });
        }
    };
    let ready: Vec<Entry<'_>> = uploaded.iter().flatten().cloned().collect();
    if ready.is_empty() {
        let refused = uploaded.into_iter().filter_map(Result::err);
        return Ok(Read {
            answers: refused.map(Err).collect(),
            ending: throttled,
        });
    }
    let built = wire::build(account, &ready, Some(state));
    let response = match executor.execute(&built.request).await {
        Ok(response) => response,
        Err(error) => {
            if error.may_have_been_applied() {
                *guard = Guard::Lost;
            }
            return Err(error);
        }
    };
    let read = wire::read(&built, &response, &ready);
    let ended = guard.after(response.result(&built.import), &read);
    let mut imported = read.answers.into_iter();
    let answers = uploaded.into_iter().map(|entry| {
        entry.and_then(|_| {
            let unread = || Err(ProviderError::needs_confirmation("no answer was read"));
            imported.next().unwrap_or_else(unread)
        })
    });
    Ok(Read {
        answers: answers.collect(),
        ending: ended.or(throttled),
    })
}

/// `group` with each message's bytes uploaded, or why they were not; and a throttle among those
/// refusals, which reaches every message after them too.
type Uploaded<'m> = (Vec<Result<Entry<'m>, ProviderError>>, Option<ProviderError>);

async fn upload<'m>(
    executor: &dyn Executor,
    account: &JmapAccountId,
    group: &[Entry<'m>],
) -> Result<Uploaded<'m>, JmapError> {
    let inline = |entry: &Entry<'_>| matches!(entry.blob, Blob::Inline);
    if !group.iter().any(inline) {
        return Ok((group.iter().cloned().map(Ok).collect(), None));
    }
    let (request, call) = wire::build_upload(account, group);
    let response = executor.execute(&request).await?;
    let answer = response.result(&call);
    let uploaded: Vec<Result<Entry<'m>, ProviderError>> = group
        .iter()
        .map(|entry| {
            let mut entry = entry.clone();
            if inline(&entry) {
                entry.blob = Blob::Uploaded(wire::uploaded_blob(entry.index, &answer)?);
            }
            Ok(entry)
        })
        .collect();
    let throttled = uploaded
        .iter()
        .filter_map(|entry| entry.as_ref().err())
        .find(|refused| refused.class() == FailureClass::RateLimited)
        .map(wire::copy_throttle);
    Ok((uploaded, throttled))
}
