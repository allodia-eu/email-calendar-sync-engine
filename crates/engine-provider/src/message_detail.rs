//! How much of each message a mail listing reads.

/// How much of each [`Message`](engine_core::mail::Message) a mail adapter's listing
/// ([`Provider::stream_email`](crate::Provider::stream_email) and the passes built on it) reads.
///
/// A host sets it when it builds the adapter, and keeps it for as long as it keeps the cursors
/// that adapter hands out: Microsoft Graph's delta link remembers the fields it was opened with,
/// so a cursor taken at one detail goes on returning that detail.
///
/// An adapter may return more than asked for; a host reads only what the detail promises.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum MessageDetail {
    /// Everything the adapter models: the whole envelope, the preview, the thread, the
    /// attachment and importance markers. What a store or a search index needs.
    #[default]
    Full,
    /// What identifies a message and its state, and nothing a person wrote: the id, the
    /// mailboxes, the keywords, the arrival time, the size and blob where the transport has
    /// them, and the `Message-ID` header ([`Envelope::message_id`]). No subject, addresses,
    /// preview or other headers.
    ///
    /// For a host that copies or compares mail rather than showing it. Reading less is
    /// faster on most servers (Exchange reads each message's recipient list for every page
    /// that asks for one), and keeps content out of the host's memory.
    ///
    /// [`Envelope::message_id`]: engine_core::mail::Envelope::message_id
    Identity,
}
