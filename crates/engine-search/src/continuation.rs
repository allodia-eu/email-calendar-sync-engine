//! What asks for the next page: where the list left off in each of its sources.
//!
//! It records a place in each source that the list has read down to, by date and key: never an
//! anchor or offset of a server's. So it means the same in another process, to another answerer,
//! and after the row at that place has gone. A source the list went on without keeps the place it
//! ended at, so its older mail is not taken for given when somebody has it after all.

use core::fmt;
use std::collections::BTreeMap;

use engine_core::{
    ids::{AccountId, MailboxId, ProviderKey},
    mail::{ListStart, MailPosition},
    time::UtcDateTime,
};
use serde::{Deserialize, Serialize};

use crate::{
    base64url,
    page::{ListOrder, MailListQuery, MailSource, PageRequest},
};

/// The form written by this build. Another is refused, never guessed at.
const VERSION: u32 = 1;

/// The most bytes a continuation is read of, beside [`MAX_PER_SOURCE`] for each source and
/// whatever the host's own authority takes.
const MAX: usize = 4 * 1024;
/// Room for a source's ids and its place. The ids servers give are well under a tenth of it.
const MAX_PER_SOURCE: usize = 8 * 1024;
/// The latest instant there is.
const END_OF_TIME: &str = "9999-12-31T23:59:59.999999999Z";

/// Asks for the page after the one it came with. Opaque: a host stores or sends it as it is, and
/// reads nothing in it.
///
/// Plain ASCII, safe in a URL. It is **not sealed**: it holds account and mailbox ids, dates and
/// provider keys that whoever has it can read, and somebody may write one. The engine checks that
/// it belongs to the request it comes back with, which is all it promises; what a reader may see
/// is decided by the accounts and credential the host asks with. A host that hands it across a
/// boundary and wants more seals the string itself.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Continuation(Box<str>);

impl Continuation {
    /// A continuation as it was handed out. Nothing is checked until a page is asked for with it.
    #[must_use]
    pub fn new(continuation: impl Into<Box<str>>) -> Self {
        Self(continuation.into())
    }

    /// The string to keep or send.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Continuation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Continuation(<{} bytes>)", self.0.len())
    }
}

/// Why a [`Continuation`] was refused. Nothing was read. The list is begun again from its first
/// page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ContinuationError {
    /// It is not a continuation, or not a whole one.
    #[error("the continuation cannot be read")]
    Malformed,
    /// Another version of the engine wrote it, in a form this one does not read.
    #[error("the continuation has another version")]
    OtherVersion,
    /// It continues a list of other mailboxes, or in another order. Also one longer than any of
    /// this query is, whatever it holds: it is not read.
    #[error("the continuation belongs to another query")]
    OtherQuery,
    /// It was made under another [`Authority`](crate::Authority).
    #[error("the continuation was made under another authority")]
    OtherAuthority,
    /// Its time has passed ([`PageRequest::valid_for`]).
    #[error("the continuation has expired")]
    Expired,
}

/// Where a list stands before a page: the place each source has been read down to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Walk {
    pub(crate) starts: BTreeMap<MailSource, ListStart>,
    /// The lowest row any page gave, which says whether a later one reaches above it.
    pub(crate) lowest: Option<(MailPosition, MailSource)>,
}

impl Walk {
    /// Where the page `request` asks for begins. An answerer calls this first: it is the check of
    /// the continuation, and does no I/O.
    ///
    /// # Errors
    ///
    /// Returns a [`ContinuationError`] when the request's continuation is not one of `query`,
    /// made under the request's authority and still valid.
    pub fn resume(query: &MailListQuery, request: &PageRequest) -> Result<Self, ContinuationError> {
        match &request.continuation {
            None => Ok(Self {
                starts: (query.sources.iter())
                    .map(|source| (source.clone(), ListStart::Top))
                    .collect(),
                lowest: None,
            }),
            Some(continuation) => read(continuation, query, request),
        }
    }

    /// Where the next rows of `source` start: after the last row of a page, from this source or
    /// another, or below the end it had when the list went on without the rest of it.
    #[must_use]
    pub fn start(&self, source: &MailSource) -> &ListStart {
        self.starts.get(source).unwrap_or(&ListStart::Top)
    }

    /// The continuation that resumes here.
    pub(crate) fn continuation(&self, order: ListOrder, request: &PageRequest) -> Continuation {
        let wire = Wire {
            v: VERSION,
            order,
            authority: request.authority.as_str().to_owned(),
            // A time past the end of the calendar is no limit.
            expires: request
                .now
                .checked_add(request.valid_for)
                .unwrap_or_else(|| END_OF_TIME.parse().expect("an instant")),
            sources: self
                .starts
                .iter()
                .map(|(source, start)| WireSource {
                    account: source.account.clone(),
                    mailbox: source.mailbox.clone(),
                    start: start.into(),
                })
                .collect(),
            lowest: self.lowest.as_ref().map(|(position, source)| WireLowest {
                source: self.starts.keys().take_while(|s| *s != source).count(),
                at: position.into(),
            }),
        };
        let json = serde_json::to_vec(&wire).expect("strings, numbers and lists always serialize");
        Continuation(base64url::encode(&json).into())
    }
}

fn read(
    continuation: &Continuation,
    query: &MailListQuery,
    request: &PageRequest,
) -> Result<Walk, ContinuationError> {
    let malformed = |_| ContinuationError::Malformed;
    // Refused by its length alone, before anything is allocated for it. Base64 writes three bytes
    // as four, and JSON a control character as six.
    let room = MAX + query.sources.len() * MAX_PER_SOURCE + request.authority.as_str().len() * 8;
    if continuation.as_str().len() > room {
        return Err(ContinuationError::OtherQuery);
    }
    let json = base64url::decode(continuation.as_str()).ok_or(ContinuationError::Malformed)?;
    let Version { v } = serde_json::from_slice(&json).map_err(malformed)?;
    if v != VERSION {
        return Err(ContinuationError::OtherVersion);
    }
    let wire: Wire = serde_json::from_slice(&json).map_err(malformed)?;
    if wire.authority != request.authority.as_str() {
        return Err(ContinuationError::OtherAuthority);
    }
    if wire.expires <= request.now {
        return Err(ContinuationError::Expired);
    }
    let listed = wire.sources.len();
    let starts: BTreeMap<MailSource, ListStart> = wire
        .sources
        .into_iter()
        .map(|source| {
            (
                MailSource::new(source.account, source.mailbox),
                source.start.into(),
            )
        })
        .collect();
    if starts.len() != listed {
        return Err(ContinuationError::Malformed);
    }
    if wire.order != query.order || !starts.keys().eq(&query.sources) {
        return Err(ContinuationError::OtherQuery);
    }
    let lowest = match wire.lowest {
        None => None,
        Some(lowest) => {
            let source = starts
                .keys()
                .nth(lowest.source)
                .ok_or(ContinuationError::Malformed)?;
            Some((lowest.at.into(), source.clone()))
        }
    };
    Ok(Walk { starts, lowest })
}

/// What every version of the form has, read before anything else is.
#[derive(Deserialize)]
struct Version {
    v: u32,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Wire {
    v: u32,
    order: ListOrder,
    authority: String,
    expires: UtcDateTime,
    sources: Vec<WireSource>,
    lowest: Option<WireLowest>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireSource {
    account: AccountId,
    mailbox: MailboxId,
    start: WireStart,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum WireStart {
    Top,
    After(WirePosition),
    Before(UtcDateTime),
}

/// A row, with its source by its place in [`Wire::sources`].
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireLowest {
    source: usize,
    at: WirePosition,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WirePosition {
    date: Option<UtcDateTime>,
    key: ProviderKey,
}

impl From<&ListStart> for WireStart {
    fn from(start: &ListStart) -> Self {
        match start {
            ListStart::Top => Self::Top,
            ListStart::After(position) => Self::After(position.into()),
            ListStart::Before(instant) => Self::Before(*instant),
        }
    }
}

impl From<WireStart> for ListStart {
    fn from(start: WireStart) -> Self {
        match start {
            WireStart::Top => Self::Top,
            WireStart::After(position) => Self::After(position.into()),
            WireStart::Before(instant) => Self::Before(instant),
        }
    }
}

impl From<&MailPosition> for WirePosition {
    fn from(position: &MailPosition) -> Self {
        Self {
            date: position.date,
            key: position.key.clone(),
        }
    }
}

impl From<WirePosition> for MailPosition {
    fn from(position: WirePosition) -> Self {
        Self {
            date: position.date,
            key: position.key,
        }
    }
}

#[cfg(test)]
#[path = "continuation_tests.rs"]
mod tests;
