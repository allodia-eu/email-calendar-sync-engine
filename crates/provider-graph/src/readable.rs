//! How a listing reads a message, and what becomes of one it cannot read.
//!
//! A page answers for many messages at once. A reader that can say "this one I could not read"
//! ([`FeedChanges::unreadable`](engine_provider::FeedChanges::unreadable)) has it named; one that
//! cannot (`stream_email`, whose store would pass over the message for good) has the page fail.

use std::collections::HashSet;

use engine_core::{ids::ProviderKey, mail::Message};
use engine_provider::{KeywordName, MessageDetail};
use serde_json::Value;

use crate::{
    error::GraphError,
    json::{req_str, wrap_id},
    normalize::message_from_json,
};

/// How a listing reads each message: at which detail, which categories are keywords, and what
/// becomes of one it cannot read.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Reading<'a> {
    pub(crate) detail: MessageDetail,
    pub(crate) names: &'a [KeywordName],
    pub(crate) unreadable: Unreadable,
    /// The messages that earlier pages of the pass removed and none has handed on whole since, for
    /// a reader that applies page by page and holds them no more. A state change of one of them is
    /// read as the whole message. `None` for a reader that takes the state change as it is.
    pub(crate) gone: Option<&'a HashSet<ProviderKey>>,
}

/// What becomes of a listed message that cannot be read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Unreadable {
    /// It fails the page.
    #[default]
    Fails,
    /// Its key is named beside the page's messages. One without a usable `id` fails the page: it
    /// cannot be named.
    Named,
}

impl Reading<'_> {
    /// The message in `doc`, or the key of `entry`, which listed it, where this reading names what
    /// it cannot read.
    pub(crate) fn message(
        self,
        entry: &Value,
        doc: &Value,
    ) -> Result<Result<Message, ProviderKey>, GraphError> {
        match message_from_json(doc, self.names) {
            Ok(message) => Ok(Ok(message)),
            Err(error) if self.unreadable == Unreadable::Named => {
                entry_key(entry).map(Err).map_err(|_| error)
            }
            Err(error) => Err(error),
        }
    }
}

/// The `ProviderKey` of a delta entry (its `id`).
pub(crate) fn entry_key(entry: &Value) -> Result<ProviderKey, GraphError> {
    wrap_id(ProviderKey::new(req_str(entry, "id")?), "message id")
}
