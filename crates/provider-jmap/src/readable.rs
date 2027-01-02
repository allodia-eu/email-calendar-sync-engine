//! One object of an answer that may not be readable, named rather than failing all of them.
//!
//! A `/get` answers for many objects at once. A reader that can say "this one I could not read"
//! ([`FeedChanges::unreadable`](engine_provider::FeedChanges::unreadable),
//! [`ListPage::unreadable`](engine_provider::ListPage::unreadable),
//! [`ScopeSync::unreadable`](engine_provider::ScopeSync::unreadable)) normalizes with the functions
//! here; one that cannot (`stream_email`, whose store would pass over the message for good)
//! normalizes with those of [`crate::mail`], and fails.

use engine_core::{
    calendar::Event,
    ids::ProviderKey,
    mail::{MailStateChange, Message},
    sync::{Keyed, NoPatch, SyncObject, SyncUpdate},
};
use engine_provider::{ScopeSync, UnreadableItem};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    calendar::event_from_json,
    error::JmapError,
    json::opt_str,
    mail::{message_from_json, state_from_json},
};

/// An object, or one that cannot be read, by its id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Readable<T> {
    Read(T),
    Unreadable(UnreadableItem),
}

impl<T: Keyed> Keyed for Readable<T> {
    fn provider_key(&self) -> &ProviderKey {
        match self {
            Self::Read(object) => object.provider_key(),
            Self::Unreadable(item) => item.key(),
        }
    }
}

impl SyncObject for Readable<Message> {
    type Patch = Readable<MailStateChange>;
}

impl SyncObject for Readable<Event> {
    type Patch = NoPatch;
}

/// [`message_from_json`], naming a message that cannot be read.
///
/// # Errors
///
/// As [`message_from_json`], for an object that has no usable id to name it by.
pub(crate) fn readable_message(value: &Value) -> Result<Readable<Message>, JmapError> {
    readable(value, message_from_json)
}

/// [`state_from_json`], naming a message whose state cannot be read.
///
/// # Errors
///
/// As [`readable_message`].
pub(crate) fn readable_state(value: &Value) -> Result<Readable<MailStateChange>, JmapError> {
    readable(value, state_from_json)
}

/// [`event_from_json`], naming an event that cannot be read.
///
/// # Errors
///
/// As [`readable_message`].
pub(crate) fn readable_event(value: &Value) -> Result<Readable<Event>, JmapError> {
    readable(value, event_from_json)
}

fn readable<T>(
    value: &Value,
    normalize: fn(&Value) -> Result<T, JmapError>,
) -> Result<Readable<T>, JmapError> {
    normalize(value).map(Readable::Read).or_else(|error| {
        let key = opt_str(value, "id").and_then(|id| ProviderKey::new(id).ok());
        key.map(|key| Readable::Unreadable(UnreadableItem::new(key, &error)))
            .ok_or(error)
    })
}

/// The objects that could be read, in their order; the ids of the others go to `unreadable`.
pub(crate) fn read<T>(objects: Vec<Readable<T>>, unreadable: &mut Vec<ProviderKey>) -> Vec<T> {
    let (read, items) = sorted(objects);
    unreadable.extend(items.into_iter().map(UnreadableItem::into_key));
    read
}

/// The events of a pass that could be read, with the others named
/// ([`ScopeSync::with_unreadable`]).
pub(crate) fn read_events(sync: ScopeSync<Readable<Event>>) -> ScopeSync<Event> {
    let (update, unreadable) = match sync.update {
        SyncUpdate::Delta {
            changed, removed, ..
        } => {
            let (read, unreadable) = sorted(changed);
            (SyncUpdate::delta(read, removed), unreadable)
        }
        SyncUpdate::Snapshot { objects, present } => {
            let (read, unreadable) = sorted(objects);
            (SyncUpdate::snapshot(read, present), unreadable)
        }
    };
    ScopeSync::new(update, sync.next_cursor).with_unreadable(unreadable)
}

/// The objects that could be read and those that could not, each in their order.
fn sorted<T>(objects: Vec<Readable<T>>) -> (Vec<T>, Vec<UnreadableItem>) {
    let mut read = Vec::with_capacity(objects.len());
    let mut unreadable = Vec::new();
    for object in objects {
        match object {
            Readable::Read(object) => read.push(object),
            Readable::Unreadable(item) => unreadable.push(item),
        }
    }
    (read, unreadable)
}
