//! Bringing an imported event or card up to date: what a replacement sends and what it answers.
//!
//! A source object can change after it was imported. A replacement stores the changed object whole
//! over the copy, only while the target still holds the version the host last saw, so an edit made
//! on the target is never written over. Like an import it tells nobody
//! ([`CalendarImporter::replace_events`](super::CalendarImporter::replace_events),
//! [`ContactImporter::replace_contacts`](super::ContactImporter::replace_contacts)).

use engine_core::{
    ids::{ContactId, EventId},
    version::RevisionTokens,
};

use super::{ContactImport, EventImport};
use crate::{ProviderError, ProviderResult};

/// One event to store over the copy an import made of it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct EventReplacement {
    /// The event as it is now, with the `UID` the copy has, and the calendar the copy is in.
    pub event: EventImport,
    /// The copy, as the import or a listing named it.
    pub key: EventId,
    /// The version of the copy the host last saw: another one there is not written over.
    pub last_seen: RevisionTokens,
}

impl EventReplacement {
    /// `event`, to store over `key` while it is still at `last_seen`.
    #[must_use]
    pub fn new(event: EventImport, key: EventId, last_seen: RevisionTokens) -> Self {
        Self {
            event,
            key,
            last_seen,
        }
    }
}

/// One card to store over the copy an import made of it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ContactReplacement {
    /// The card as it is now, with the `UID` the copy has, and the address book the copy is in.
    pub card: ContactImport,
    /// The copy, as the import or a listing named it.
    pub key: ContactId,
    /// The version of the copy the host last saw: another one there is not written over.
    pub last_seen: RevisionTokens,
}

impl ContactReplacement {
    /// `card`, to store over `key` while it is still at `last_seen`.
    #[must_use]
    pub fn new(card: ContactImport, key: ContactId, last_seen: RevisionTokens) -> Self {
        Self {
            card,
            key,
            last_seen,
        }
    }
}

/// What became of a replacement the target answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplaceOutcome {
    /// The object is stored, at the revision the target reported. Empty where it reported none:
    /// the host reads the object for it, and for what is there by then.
    Replaced(RevisionTokens),
    /// The copy is no longer at the version the host last saw. Nothing was written.
    Changed,
    /// The copy is not there any more. Nothing was written.
    Gone,
    /// The target itself tells the copy's parties of changes to it, so storing over it would send
    /// them a message (a cancellation, where the server follows RFC 6638 §3.2.1.2). Nothing was
    /// written. An event the calendar already held before the import can be one; an event the
    /// import stored is not, unless another client has since handed its parties to the server.
    WouldNotify,
}

/// The answers of a target that has no replacement.
pub(super) fn unsupported(count: usize) -> Vec<ProviderResult<ReplaceOutcome>> {
    (0..count)
        .map(|_| {
            Err(ProviderError::permanent(
                "not sent: the target cannot replace an imported object",
            ))
        })
        .collect()
}

#[cfg(test)]
#[path = "replace_tests.rs"]
mod tests;
