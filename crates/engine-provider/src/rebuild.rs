//! A message's source put together from what the server holds, for a message it cannot
//! give back whole: [`MessageRebuilder`].
//!
//! Never reached through [`Provider::fetch_message_source`](crate::Provider::fetch_message_source),
//! which answers the server's own bytes or a failure. A host that shows a message's source
//! must not be handed a reconstruction as the original, so a host that accepts a loss in
//! fidelity asks for one by name, through
//! [`Provider::message_rebuilder`](crate::Provider::message_rebuilder).

use async_trait::async_trait;
use engine_core::{ids::AccountId, mail::Message, raw::RawMime};

use crate::ProviderResult;

/// What a rebuilt source does not carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum LeftOut {
    /// The server's transport headers (`Received`, signatures, spam verdicts, structure).
    TransportHeaders,
    /// An attached message, which the server would give back only as a message of its own.
    ItemAttachment,
    /// An attachment that is a link to a file held elsewhere.
    ReferenceAttachment,
}

impl LeftOut {
    /// The code a host records, stable across releases.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TransportHeaders => "transport_headers",
            Self::ItemAttachment => "item_attachment",
            Self::ReferenceAttachment => "reference_attachment",
        }
    }
}

/// A message source built from the server's data about the message, and what that left out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RebuiltSource {
    mime: RawMime,
    left_out: Vec<LeftOut>,
}

impl RebuiltSource {
    /// A rebuilt source that lacks the `left_out` parts of the original.
    #[must_use]
    pub fn new(mime: RawMime, left_out: Vec<LeftOut>) -> Self {
        Self { mime, left_out }
    }

    /// The rebuilt bytes.
    #[must_use]
    pub fn mime(&self) -> &RawMime {
        &self.mime
    }

    /// What the original had that the rebuilt bytes lack, without repeats.
    #[must_use]
    pub fn left_out(&self) -> &[LeftOut] {
        &self.left_out
    }

    /// The rebuilt bytes, handed on.
    #[must_use]
    pub fn into_mime(self) -> RawMime {
        self.mime
    }
}

/// An adapter that can put a message's source together from its fields.
#[async_trait]
pub trait MessageRebuilder: Send + Sync {
    /// Rebuilds `message`'s source: the original's addressing, subject, `Message-ID` and date,
    /// its bodies and its file attachments, in a structure of the adapter's own. The result
    /// is not the original, and [`RebuiltSource::left_out`] says what it lacks.
    ///
    /// # Errors
    ///
    /// A classified [`ProviderError`](crate::ProviderError), as for
    /// [`Provider::fetch_message_source`](crate::Provider::fetch_message_source).
    async fn rebuild_message_source(
        &self,
        account: &AccountId,
        message: &Message,
    ) -> ProviderResult<RebuiltSource>;
}
