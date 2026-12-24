//! One object of an answer that may not be readable, named rather than failing all of them.
//!
//! A `/get` answers for many objects at once. A reader that can say "this one I could not read"
//! ([`FeedChanges::unreadable`](engine_provider::FeedChanges::unreadable),
//! [`ListPage::unreadable`](engine_provider::ListPage::unreadable)) normalizes with the functions
//! here; one that cannot (`stream_email`, whose store would pass over the message for good)
//! normalizes with those of [`crate::mail`], and fails.

use engine_core::{
    ids::ProviderKey,
    mail::{MailStateChange, Message},
    sync::{Keyed, SyncObject},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    error::JmapError,
    json::opt_str,
    mail::{message_from_json, state_from_json},
};

/// An object, or the id of one that cannot be read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Readable<T> {
    Read(T),
    Unreadable(ProviderKey),
}

impl<T: Keyed> Keyed for Readable<T> {
    fn provider_key(&self) -> &ProviderKey {
        match self {
            Self::Read(object) => object.provider_key(),
            Self::Unreadable(key) => key,
        }
    }
}

impl SyncObject for Readable<Message> {
    type Patch = Readable<MailStateChange>;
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

fn readable<T>(
    value: &Value,
    normalize: fn(&Value) -> Result<T, JmapError>,
) -> Result<Readable<T>, JmapError> {
    normalize(value).map(Readable::Read).or_else(|error| {
        let key = opt_str(value, "id").and_then(|id| ProviderKey::new(id).ok());
        key.map(Readable::Unreadable).ok_or(error)
    })
}

/// The objects that could be read, in their order; the ids of the others go to `unreadable`.
pub(crate) fn read<T>(objects: Vec<Readable<T>>, unreadable: &mut Vec<ProviderKey>) -> Vec<T> {
    let read = objects.into_iter().filter_map(|object| match object {
        Readable::Read(object) => Some(object),
        Readable::Unreadable(key) => {
            unreadable.push(key);
            None
        }
    });
    read.collect()
}
