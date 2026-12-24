//! The normalized mail object.

use std::collections::BTreeSet;

use serde::Serialize;

use super::{
    Category, EmailBodyPart, Envelope, Keyword, MessageMetadata, SystemKeyword, ThreadRef,
};
use crate::{
    attachment::Attachment,
    extended::ExtendedProperties,
    ids::{BlobId, MailboxId, MessageId, ThreadId},
    membership::Memberships,
    time::UtcDateTime,
    version::RevisionTokens,
};

/// A stored mail object — a *provider* object, not a deduplicated RFC 5322
/// message.
///
/// Identity is [`MessageId`] (opaque, provider-assigned; the IMAP adapter
/// synthesizes a stable key from `(mailbox, UIDVALIDITY, UID)`). Membership in
/// mailboxes/labels is a separate, non-empty set: a JMAP/Gmail object carries
/// several memberships, while two IMAP copies in different folders are *distinct*
/// `Message`s each with a single membership. Keywords are the per-object state
/// axis. Timestamps are kept separately — `received_at` (the internal delivery
/// date), `sent_at` (the `Date` header instant), and `last_modified` — as
/// required by `modeling.md`.
///
/// UI/search deduplication across copies is presentation policy, applied above
/// this type; it never collapses two provider objects into one here.
///
/// **Serialize-only, deliberately.** A whole `Message` is never what storage holds: the store
/// keeps its immutable half as a [`MailContent`](super::MailContent) payload and its mutable half
/// in the `message` row and the `membership` junction. Deriving `Deserialize` here would let a
/// caller decode a payload straight into a `Message` and get one whose keywords, filing and
/// revision tokens are silently empty — which is how four live assertions came to test that a flag
/// had *not* moved. Storage decodes into [`StoredContent`](super::StoredContent) and rebuilds
/// through [`Message::from_parts`](super::Message::from_parts).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Message {
    /// The provider object id.
    pub id: MessageId,
    /// The blob holding the raw RFC 5322 bytes; `None` until known. Not stable
    /// across writes (RFC 8620 §6).
    pub blob_id: Option<BlobId>,
    /// The thread this message belongs to, if threading is resolved, and whether
    /// the provider assigned that id or the engine derived it.
    ///
    /// **Not carried by the stored payload** ([`MailContent`](super::MailContent)): a thread id is
    /// mutable state the message row owns, so a payload that carried one could disagree with
    /// it. Absent when decoded straight from storage, and filled by whatever composes a
    /// `Message` back out of the row.
    #[serde(default)]
    pub thread: Option<ThreadRef>,
    /// The mailboxes/labels this message belongs to (always at least one).
    pub mailboxes: Memberships<MailboxId>,
    /// The keywords applied to this message.
    ///
    /// **Not carried by the stored payload** ([`MailContent`](super::MailContent)), for the same
    /// reason as [`thread`](Message::thread): keywords move without the provider ever
    /// re-sending the object, and their home is the message row plus the membership junction.
    #[serde(default)]
    pub keywords: BTreeSet<Keyword>,
    /// The categories the message carries; empty where the provider keeps none.
    ///
    /// **Not carried by the stored payload**, for the same reason as
    /// [`keywords`](Message::keywords): its home is the membership junction.
    #[serde(default)]
    pub categories: BTreeSet<Category>,
    /// The size of the raw message in octets, if known.
    pub size: Option<u64>,
    /// The delivery/internal date (IMAP internal date, JMAP `receivedAt`): when the message
    /// arrived.
    ///
    /// `None` from a provider means the server gave none, or none that can be read. A message read
    /// back from a store then carries the instant this device first stored it
    /// ([`StoredState::arrived`](super::StoredState::arrived)).
    pub received_at: Option<UtcDateTime>,
    /// The instant from the `Date` header (JMAP `sentAt`), normalized to UTC; `None` when the
    /// header is absent or does not parse. A message read over IMAP before `NORMALIZER_VERSION`
    /// 17 has none until the re-snapshot re-reads it (`modeling.md` maps each transport).
    pub sent_at: Option<UtcDateTime>,
    /// When the object was last modified at the provider.
    ///
    /// **Not carried by the stored payload** — it moves when the message's *state* moves, so its
    /// home is the message row ([`MailState`](super::MailState)).
    #[serde(default)]
    pub last_modified: Option<UtcDateTime>,
    /// The parsed addressing/threading headers.
    pub envelope: Envelope,
    /// A short snippet for list views (≤256 characters; JMAP `preview`).
    pub preview: Option<String>,
    /// Whether the message has a non-inline attachment (server-set heuristic).
    pub has_attachment: bool,
    /// The full normalized MIME tree, when synced (absent at metadata-only
    /// tiers).
    pub mime_structure: Option<EmailBodyPart>,
    /// The normalized attachments.
    pub attachments: Vec<Attachment>,
    /// The reply-unique body text (the part unique to this message), used for
    /// snippets and indexing, when available (e.g. Graph `uniqueBody`).
    pub reply_unique_text: Option<String>,
    /// Per-object revision tokens, if the provider supplies any.
    ///
    /// **Not carried by the stored payload**: an IMAP `MODSEQ` bumps on a flag change and a
    /// Graph `ChangeKey` on an `isRead` edit, so these move with the message's state, not with
    /// its bytes. Their home is the message row ([`MailState`](super::MailState)).
    #[serde(default)]
    pub revisions: RevisionTokens,
    /// Preserved provider-defined extended properties.
    pub extended: ExtendedProperties,
}

impl Message {
    /// Creates a message with the given id and mailbox membership, and empty
    /// defaults elsewhere.
    #[must_use]
    pub fn new(id: MessageId, mailboxes: Memberships<MailboxId>) -> Self {
        Self {
            id,
            blob_id: None,
            thread: None,
            mailboxes,
            keywords: BTreeSet::new(),
            categories: BTreeSet::new(),
            size: None,
            received_at: None,
            sent_at: None,
            last_modified: None,
            envelope: Envelope::default(),
            preview: None,
            has_attachment: false,
            mime_structure: None,
            attachments: Vec::new(),
            reply_unique_text: None,
            revisions: RevisionTokens::none(),
            extended: ExtendedProperties::new(),
        }
    }

    /// The id of the thread this message belongs to, whatever its provenance.
    #[must_use]
    pub fn thread_id(&self) -> Option<&ThreadId> {
        self.thread.as_ref().map(|thread| &thread.id)
    }

    /// Returns `true` if the given keyword is set.
    #[must_use]
    pub fn has_keyword(&self, keyword: &Keyword) -> bool {
        self.keywords.contains(keyword)
    }

    /// Returns `true` if the given system keyword is set.
    #[must_use]
    pub fn has_system_keyword(&self, keyword: SystemKeyword) -> bool {
        self.keywords.contains(&Keyword::system(keyword))
    }

    /// Returns `true` if the message is a draft (`$draft`).
    #[must_use]
    pub fn is_draft(&self) -> bool {
        self.has_system_keyword(SystemKeyword::Draft)
    }

    /// Returns `true` if the message is unread.
    ///
    /// Per RFC 8621 §2, a message counts as unread when it has neither `$seen`
    /// nor `$draft` — a draft is never "unread".
    #[must_use]
    pub fn is_unread(&self) -> bool {
        !self.has_system_keyword(SystemKeyword::Seen) && !self.is_draft()
    }

    /// What this message carries beside its bytes and placement, as a write asks for it: the
    /// one mapping from a message read at a source to the metadata stored with it at a target
    /// ([`MessageMetadata`]).
    ///
    /// ⚠️ Call it on a message a **provider** returned. One read back from a store may carry this
    /// device's date as its [`received_at`](Self::received_at), where the server gave none, and a
    /// target would keep that as when the message arrived.
    #[must_use]
    pub fn metadata(&self) -> MessageMetadata {
        let metadata = MessageMetadata::default().with_keywords(self.keywords.clone());
        match self.received_at {
            Some(at) => metadata.with_received_at(at),
            None => metadata,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(id: &str, mailbox: &str) -> Message {
        Message::new(
            MessageId::try_from(id).unwrap(),
            Memberships::of_one(MailboxId::try_from(mailbox).unwrap()),
        )
    }

    #[test]
    fn a_message_hands_over_its_keywords_and_arrival_time_as_metadata() {
        let mut read = message("m1", "inbox");
        assert!(read.metadata().is_empty());

        read.keywords
            .insert(Keyword::system(SystemKeyword::Flagged));
        read.received_at = Some("2019-02-03T04:05:06Z".parse().unwrap());

        assert_eq!(
            read.metadata(),
            MessageMetadata::default()
                .with_keyword(Keyword::system(SystemKeyword::Flagged))
                .with_received_at("2019-02-03T04:05:06Z".parse().unwrap())
        );
    }

    #[test]
    fn new_message_is_unread_until_seen() {
        let mut msg = message("m1", "inbox");
        assert!(msg.is_unread());
        assert!(!msg.is_draft());

        msg.keywords.insert(Keyword::system(SystemKeyword::Seen));
        assert!(!msg.is_unread());
    }

    #[test]
    fn a_draft_is_not_unread() {
        let mut msg = message("m1", "drafts");
        msg.keywords.insert(Keyword::system(SystemKeyword::Draft));
        assert!(msg.is_draft());
        assert!(!msg.is_unread());
    }

    #[test]
    fn user_keyword_lookup() {
        let mut msg = message("m1", "inbox");
        let project = Keyword::new("project-x").unwrap();
        assert!(!msg.has_keyword(&project));
        msg.keywords.insert(project.clone());
        assert!(msg.has_keyword(&project));
    }
}
