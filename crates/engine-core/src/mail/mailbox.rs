//! Mail collections (mailboxes, folders, labels).

use serde::{Deserialize, Serialize};

use super::{MailboxAccess, MailboxRole};
use crate::{extended::ExtendedProperties, ids::MailboxId, version::RevisionTokens};

/// A mail collection: a mailbox, folder, or label.
///
/// Identity ([`MailboxId`]), normalized [`role`](MailboxRole), and display name
/// are three separate things. Membership of messages in this collection is
/// modeled on the message side, not here.
///
/// The caller's **access rights** are a universal field ([`access`](Mailbox::access)),
/// not a provider extra: both mail protocols that share mailboxes standardise them (JMAP
/// `MailboxRights`, RFC 8621 §2; IMAP ACL, RFC 4314), and there is no usable answer above
/// the collection — see [`MailboxAccess`] (`modeling.md`). So are what the hierarchy allows
/// here, [`accepts_children`](Mailbox::accepts_children) and
/// [`selectable`](Mailbox::selectable).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Mailbox {
    /// The collection's stable id.
    pub id: MailboxId,
    /// The display name.
    pub name: String,
    /// The parent collection for hierarchical providers; `None` at the top
    /// level.
    pub parent: Option<MailboxId>,
    /// The normalized role, if this collection has one.
    pub role: Option<MailboxRole>,
    /// A provider-supplied sort hint (JMAP `sortOrder`); lower sorts first.
    pub sort_order: u32,
    /// Whether the user is subscribed to this collection (IMAP subscription).
    pub subscribed: bool,
    /// How many messages in this collection are unread, as **the server counts
    /// them** — not as the synced window does. `None` means the provider did not
    /// report one, which a host must not read as zero.
    ///
    /// Server-side rather than derived because a store holds only the synced
    /// window (a host may sync three months of a mailbox holding years), so
    /// counting rows answers a different question than the one a folder badge
    /// asks. All four mail transports report it: JMAP `unreadEmails`, IMAP
    /// `STATUS (UNSEEN)`, Gmail `messagesUnread`, Graph `unreadItemCount`.
    ///
    /// Counts **messages**, not conversations — JMAP alone offers the
    /// conversation form (`unreadThreads`), so a portable field cannot mean that.
    #[serde(default)]
    pub unread_count: Option<u32>,
    /// How many messages this collection holds, all time, as **the server counts
    /// them** — read or not, inside the synced window or beyond it. `None` means the
    /// provider did not report one, which a host must not read as zero.
    ///
    /// Server-side for the same reason as [`unread_count`](Mailbox::unread_count): beside
    /// it, this is what lets a host tell that older mail remains on the server when every
    /// unread message is already local. JMAP `totalEmails`, IMAP `STATUS (MESSAGES)`, Graph
    /// `totalItemCount` and Gmail `messagesTotal` (a `labels.get` per label) report it; Gmail's
    /// synthetic archive home, which is no label, carries `None`, as does a label whose `get`
    /// failed. Counts **messages**, not conversations.
    #[serde(default)]
    pub total_count: Option<u32>,
    /// How many octets the messages in this collection take, as **the server measures them**.
    /// `None` means the provider did not report one, which a host must not read as zero.
    ///
    /// The server's own measure, not a sum of RFC 822 sizes: Graph's
    /// `PR_MESSAGE_SIZE_EXTENDED` counts the MAPI store, so it is close to but not the MIME a
    /// copy would hold. Only Graph reports it today; JMAP and Gmail have no such property,
    /// and IMAP's `STATUS (SIZE)` (RFC 8438) is not asked for.
    #[serde(default)]
    pub size: Option<u64>,
    /// What the caller may do in this collection.
    ///
    /// `#[serde(default)]`, so a mailbox stored before rights existed still loads — as
    /// [`owner`](MailboxAccess::owner), which is what every caller implicitly assumed while
    /// there was no field. Its scope is then read again
    /// ([`SyncScope::reader_version`](crate::sync::SyncScope::reader_version)), so the default is
    /// what a row says only until the next sync replaces it with the server's answer.
    #[serde(default)]
    pub access: MailboxAccess,
    /// Whether a collection may be made inside this one, or moved into it. `false` only where
    /// the provider says so: an IMAP `\Noinferiors` or delimiter-less folder, a JMAP mailbox
    /// without `mayCreateChild`, a Gmail system label. `true` claims nothing, because the server
    /// still refuses what it will not hold.
    ///
    /// A portable field rather than a right in [`extended`](Mailbox::extended) because a host
    /// decides from it what to offer, and all four transports can answer it.
    #[serde(default = "accepts_children_unless_told")]
    pub accepts_children: bool,
    /// Whether the collection can be opened to list its messages. `false` for a level of the
    /// hierarchy that holds none: IMAP `\Noselect` (Gmail's `[Gmail]`, a server's parent of a
    /// nested folder), or a JMAP mailbox without `mayReadItems`. A host keeps it in the tree,
    /// so its children stay under it, and neither opens nor syncs it.
    #[serde(default = "selectable_unless_stated")]
    pub selectable: bool,
    /// Whether filing a message here moves it or labels it ([`MailboxKind`]).
    #[serde(default)]
    pub kind: MailboxKind,
    /// Per-object revision tokens, if the provider supplies any.
    pub revisions: RevisionTokens,
    /// Preserved provider-defined extended properties.
    pub extended: ExtendedProperties,
}

impl Mailbox {
    /// Creates a top-level mailbox with the given id and name, no role, owner rights, and
    /// default metadata.
    #[must_use]
    pub fn new(id: MailboxId, name: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            parent: None,
            role: None,
            sort_order: 0,
            subscribed: true,
            unread_count: None,
            total_count: None,
            size: None,
            access: MailboxAccess::owner(),
            accepts_children: true,
            selectable: true,
            kind: MailboxKind::Folder,
            revisions: RevisionTokens::none(),
            extended: ExtendedProperties::new(),
        }
    }
}

/// What a message's membership of a mailbox means.
///
/// A host offers the two differently: a message is **moved** into a folder, out of wherever it
/// was, and is **given** a label, staying where it is ([`LabelId`](super::LabelId)).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MailboxKind {
    /// A place: a message filed here is usually filed nowhere else. Every IMAP and Graph
    /// folder, every JMAP mailbox, and Gmail's system labels (Inbox, Sent, Trash, …).
    #[default]
    Folder,
    /// A tag the person created: a message carries any number of them beside its place. A Gmail
    /// user label (`type: user`).
    Label,
}

const fn accepts_children_unless_told() -> bool {
    true
}

/// A row stored before [`Mailbox::selectable`] existed is a folder a host could open.
const fn selectable_unless_stated() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(value: &str) -> MailboxId {
        MailboxId::try_from(value).unwrap()
    }

    #[test]
    fn new_mailbox_has_sensible_defaults() {
        let mailbox = Mailbox::new(id("inbox"), "Inbox");
        assert_eq!(mailbox.name, "Inbox");
        assert!(mailbox.parent.is_none());
        assert!(mailbox.role.is_none());
        assert!(mailbox.subscribed);
        assert!(mailbox.selectable);
        assert_eq!(mailbox.kind, MailboxKind::Folder);
        // Absent, not zero: a mailbox nobody has counted yet is not an empty one.
        assert!(mailbox.unread_count.is_none());
        assert!(mailbox.total_count.is_none());
        // Owner rights: the constructor builds a credential's own folder, and an adapter
        // that learns narrower rights overwrites the field.
        assert_eq!(mailbox.access, MailboxAccess::owner());
    }

    #[test]
    fn total_count_and_size_roundtrip_and_a_payload_without_them_still_loads() {
        let mut counted = Mailbox::new(id("inbox"), "Inbox");
        counted.total_count = Some(1200);
        counted.size = Some(5_000_000_000);
        let json = serde_json::to_string(&counted).unwrap();
        assert_eq!(serde_json::from_str::<Mailbox>(&json).unwrap(), counted);

        // A row stored before the field existed reads as "not reported", not zero.
        let stored_earlier = serde_json::to_string(&serde_json::json!({
            "id": "inbox",
            "name": "Inbox",
            "parent": null,
            "role": null,
            "sort_order": 0,
            "subscribed": true,
            "unread_count": 3,
            "revisions": RevisionTokens::none(),
            "extended": ExtendedProperties::new(),
        }))
        .unwrap();
        let loaded: Mailbox = serde_json::from_str(&stored_earlier).unwrap();
        assert_eq!(loaded.unread_count, Some(3));
        assert!(loaded.total_count.is_none());
        assert!(loaded.size.is_none());
    }

    #[test]
    fn unread_count_roundtrips_and_a_payload_without_it_still_loads() {
        let mut counted = Mailbox::new(id("inbox"), "Inbox");
        counted.unread_count = Some(545);
        let json = serde_json::to_string(&counted).unwrap();
        assert_eq!(serde_json::from_str::<Mailbox>(&json).unwrap(), counted);

        // A row stored before this field existed deserializes to "not reported"
        // rather than failing the read — the store is JSON payloads, so this is
        // what spares the schema a migration.
        let stored_earlier = serde_json::to_string(&serde_json::json!({
            "id": "inbox",
            "name": "Inbox",
            "parent": null,
            "role": null,
            "sort_order": 0,
            "subscribed": true,
            "revisions": RevisionTokens::none(),
            "extended": ExtendedProperties::new(),
        }))
        .unwrap();
        let loaded: Mailbox = serde_json::from_str(&stored_earlier).unwrap();
        assert!(loaded.unread_count.is_none());
        assert!(loaded.total_count.is_none());
        // The same row predates rights too, and reads as what callers assumed before there
        // was a field: the owner's.
        assert_eq!(loaded.access, MailboxAccess::owner());
        // Nothing was known against it, so nothing is withheld: the server still answers.
        assert!(loaded.accepts_children);
        // Every folder stored before the field existed was one a host could open.
        assert!(loaded.selectable);
    }

    #[test]
    fn narrower_rights_survive_the_json_roundtrip() {
        // A shared, read-only mailbox is the case the field exists for: it must survive
        // being stored and read back, since that is how a host learns not to offer a write.
        let mut shared = Mailbox::new(id("Shared Folders/bob@test.local/INBOX"), "INBOX");
        shared.access = MailboxAccess::reader();
        let json = serde_json::to_string(&shared).unwrap();
        let back: Mailbox = serde_json::from_str(&json).unwrap();
        assert_eq!(back, shared);
        assert!(back.access.may_read_items && !back.access.may_add_items);
    }

    #[test]
    fn a_new_mailbox_accepts_children_and_a_refusal_roundtrips() {
        let mut mailbox = Mailbox::new(id("inbox"), "Inbox");
        assert!(mailbox.accepts_children);
        mailbox.accepts_children = false;
        let json = serde_json::to_string(&mailbox).unwrap();
        assert!(
            !serde_json::from_str::<Mailbox>(&json)
                .unwrap()
                .accepts_children
        );
    }

    #[test]
    fn a_container_roundtrips_as_one() {
        let mut container = Mailbox::new(id("work"), "Work");
        container.selectable = false;
        let json = serde_json::to_string(&container).unwrap();
        assert_eq!(serde_json::from_str::<Mailbox>(&json).unwrap(), container);
    }

    #[test]
    fn hierarchy_and_role_roundtrip() {
        let mut child = Mailbox::new(id("work/clients"), "Clients");
        child.parent = Some(id("work"));
        child.role = Some(MailboxRole::Archive);
        let json = serde_json::to_string(&child).unwrap();
        assert_eq!(serde_json::from_str::<Mailbox>(&json).unwrap(), child);
    }

    #[test]
    fn a_label_mailbox_roundtrips_and_one_stored_before_kinds_is_a_folder() {
        let mut label = Mailbox::new(id("Label_17"), "Project X");
        label.kind = MailboxKind::Label;
        let json = serde_json::to_value(&label).unwrap();
        assert_eq!(json["kind"], "label");
        assert_eq!(
            serde_json::from_value::<Mailbox>(json.clone()).unwrap(),
            label
        );

        let mut stored_earlier = json;
        stored_earlier.as_object_mut().unwrap().remove("kind");
        let loaded: Mailbox = serde_json::from_value(stored_earlier).unwrap();
        assert_eq!(loaded.kind, MailboxKind::Folder);
    }
}
