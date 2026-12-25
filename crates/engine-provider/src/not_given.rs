//! The messages a pass went past without having them.

use engine_core::ids::ProviderKey;

use crate::EmailChunk;

/// A message the server holds and, asked twice, did not give to a pass: the content of a new one,
/// or the flags of one already stored.
///
/// The pass goes on without it, since one such message would otherwise stop its folder, so a host
/// says that it is missing (a log line, for example). It counts as present and is never removed for
/// this. New content is not asked for again until the scope is read afresh.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct NotGiven {
    /// The message.
    pub key: ProviderKey,
    /// What the server did.
    pub reason: NotGivenReason,
}

impl NotGiven {
    /// The server did not give `key`, for `reason`.
    #[must_use]
    pub fn new(key: ProviderKey, reason: NotGivenReason) -> Self {
        Self { key, reason }
    }
}

/// What a server did about a message it holds and did not give.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum NotGivenReason {
    /// It answered as if all were well, with nothing for the message or without what was asked.
    NoAnswer,
    /// It refused the message, or ended the session over it, while it answered for others.
    Refused,
}

impl EmailChunk {
    /// Names the messages the pass went past since the chunk before.
    #[must_use]
    pub fn with_not_given(mut self, not_given: Vec<NotGiven>) -> Self {
        self.not_given = not_given;
        self
    }

    /// The messages the server holds and did not give, on the chunk whose cursor moves past them.
    /// An answer that came and could not be read is not among them: that fails the pass.
    #[must_use]
    pub fn not_given(&self) -> &[NotGiven] {
        &self.not_given
    }
}
