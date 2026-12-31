//! Outbound mail-mutation shapes (mark-read/flag, labels, move, delete).
//!
//! These mirror the calendar [`EventWrite`](crate::EventWrite)/
//! [`EventDeletion`](crate::EventDeletion) pair: a serializable request a caller
//! stores as a durable outbox `PendingOp` payload before the side effect, plus a
//! receipt the outbox records on success.
//!
//! A mutation targets one already-synced [`Message`](engine_core::mail::Message) by
//! its provider key and changes one of its three independent axes (`modeling.md`):
//! its [`Keyword`]s (the user-settable read/flagged state), its mailbox membership
//! (collection placement — the mechanism behind a move and a Trash "delete"), or its
//! existence (a permanent delete). The shape is provider-neutral — JMAP expresses all
//! three as one `Email/set` (a `keywords/*`/`mailboxIds/*` patch or a `destroy`),
//! while IMAP maps them to `UID STORE`, `UID MOVE`, and `UID EXPUNGE` respectively.
//!
//! A label ([`LabelId`]) lives on whichever axis its provider keeps it on: a keyword (IMAP,
//! JMAP), a mailbox the message is filed in beside its folder (a Gmail label), or a category
//! (Graph). [`MailEdit::set_labels`] splits one change of labels into the edits for each axis.

use std::collections::BTreeSet;

use engine_core::{
    ids::{MailboxId, ProviderKey},
    mail::{Category, Keyword, LabelId, SystemKeyword},
};
use serde::{Deserialize, Serialize};

/// A request to mutate one already-synced mail object.
///
/// Every variant names its `target` message by provider key; the outbox serialises
/// ops sharing a target so two edits of one message never race. Serializable so it
/// can be stored as a durable outbox payload before the side effect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MailEdit {
    /// Add and/or remove keywords on a message — mark read/unread (`$seen`),
    /// flag/unflag (`$flagged`), and any other keyword. IMAP `UID STORE ±FLAGS`;
    /// JMAP `Email/set` `keywords/*` patch. `add` and `remove` must be disjoint; an
    /// empty set on either side is a no-op for that direction.
    SetKeywords {
        /// The message to edit.
        target: ProviderKey,
        /// Keywords to set.
        add: BTreeSet<Keyword>,
        /// Keywords to clear.
        remove: BTreeSet<Keyword>,
    },
    /// File a message in and take it out of mailboxes **beside** the one it is in, leaving every
    /// other mailbox as it was: a Gmail label (`messages.modify` `addLabelIds`/`removeLabelIds`).
    /// JMAP `Email/set` `mailboxIds/<id>` patches. Not a move: the message stays wherever else it
    /// is filed. Refused, as a failure no retry fixes, by IMAP, where a message is in one folder.
    /// `add` and `remove` must be disjoint.
    SetMailboxes {
        /// The message to edit.
        target: ProviderKey,
        /// Mailboxes to file it in.
        add: BTreeSet<MailboxId>,
        /// Mailboxes to take it out of.
        remove: BTreeSet<MailboxId>,
    },
    /// Add and/or remove categories on a message (Graph `categories`), leaving the rest. Graph
    /// writes the whole list, so the provider reads it and writes it back changed under
    /// `If-Match`; names match ignoring case, as Outlook's do. Refused, as a failure no retry
    /// fixes, by every provider without categories. `add` and `remove` must be disjoint.
    SetCategories {
        /// The message to edit.
        target: ProviderKey,
        /// Categories to add.
        add: BTreeSet<Category>,
        /// Categories to remove.
        remove: BTreeSet<Category>,
    },
    /// Move a message to another mailbox — a folder change, and the mechanism behind
    /// "move to Trash" (the caller resolves the Trash mailbox). IMAP `UID MOVE`; JMAP
    /// `Email/set` `mailboxIds` patch.
    ///
    /// Without a `source` the message ends up in exactly the destination. With one, a provider
    /// that files a message in several mailboxes at once (Gmail, JMAP) takes it out of the source
    /// alone and keeps every other mailbox it is in, its labels included, as Gmail's own move does.
    /// So a host whose "delete" is to put a message in Trash wherever it was filed names no source.
    MoveTo {
        /// The message to move.
        target: ProviderKey,
        /// The destination mailbox.
        destination: MailboxId,
        /// The mailbox the message is moved out of: the folder it was shown in.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<MailboxId>,
    },
    /// **Permanently** delete a message — irreversible, not a Trash move. IMAP
    /// `UID STORE +FLAGS (\Deleted)` then `UID EXPUNGE`; JMAP `Email/set` `destroy`.
    ///
    /// A JMAP message in Trash and in other mailboxes leaves Trash alone, as the server has it
    /// filed when the delete runs; one that is no longer in the account's Trash is left as it is,
    /// a [`Conflict`](engine_core::error::FailureClass::Conflict). An IMAP message is deleted
    /// from the folder its key names, and is a `Conflict` where it has left that; Gmail and Graph
    /// delete it wherever it is. So a host offers this for a message it shows in Trash, and syncs
    /// after a `Conflict`. Which mailboxes a queued one takes the message out of is
    /// [`MailRemoval::takes_out_of`](crate::MailRemoval::takes_out_of), as for a move.
    Delete {
        /// The message to delete.
        target: ProviderKey,
    },
}

impl MailEdit {
    /// Marks a message read (`add $seen`) or unread (`remove $seen`).
    #[must_use]
    pub fn mark_seen(target: ProviderKey, seen: bool) -> Self {
        Self::toggle_keyword(target, SystemKeyword::Seen, seen)
    }

    /// Flags (`add $flagged`) or unflags (`remove $flagged`) a message.
    #[must_use]
    pub fn set_flagged(target: ProviderKey, flagged: bool) -> Self {
        Self::toggle_keyword(target, SystemKeyword::Flagged, flagged)
    }

    /// Adds the keyword when `set`, else removes it.
    fn toggle_keyword(target: ProviderKey, keyword: SystemKeyword, set: bool) -> Self {
        let keyword = Keyword::system(keyword);
        let (add, remove) = if set {
            (BTreeSet::from([keyword]), BTreeSet::new())
        } else {
            (BTreeSet::new(), BTreeSet::from([keyword]))
        };
        Self::SetKeywords {
            target,
            add,
            remove,
        }
    }

    /// The edits that add the labels in `add` to `target` and remove those in `remove`: at most
    /// one per axis, [`SetKeywords`](Self::SetKeywords) for keywords,
    /// [`SetMailboxes`](Self::SetMailboxes) for label mailboxes and
    /// [`SetCategories`](Self::SetCategories) for categories. Empty when both sets are; a label
    /// in both is removed.
    #[must_use]
    pub fn set_labels(
        target: &ProviderKey,
        add: &BTreeSet<LabelId>,
        remove: &BTreeSet<LabelId>,
    ) -> Vec<Self> {
        let mut keywords = (BTreeSet::new(), BTreeSet::new());
        let mut mailboxes = (BTreeSet::new(), BTreeSet::new());
        let mut categories = (BTreeSet::new(), BTreeSet::new());
        let sides = add
            .iter()
            .filter(|label| !is_removed(label, remove))
            .map(|label| (label, true))
            .chain(remove.iter().map(|label| (label, false)));
        for (label, adding) in sides {
            match label {
                LabelId::Keyword(k) => side(&mut keywords, adding).insert(k.clone()),
                LabelId::Mailbox(m) => side(&mut mailboxes, adding).insert(m.clone()),
                LabelId::Category(c) => side(&mut categories, adding).insert(c.clone()),
            };
        }
        let mut edits = Vec::new();
        if !keywords.0.is_empty() || !keywords.1.is_empty() {
            edits.push(Self::SetKeywords {
                target: target.clone(),
                add: keywords.0,
                remove: keywords.1,
            });
        }
        if !mailboxes.0.is_empty() || !mailboxes.1.is_empty() {
            edits.push(Self::SetMailboxes {
                target: target.clone(),
                add: mailboxes.0,
                remove: mailboxes.1,
            });
        }
        if !categories.0.is_empty() || !categories.1.is_empty() {
            edits.push(Self::SetCategories {
                target: target.clone(),
                add: categories.0,
                remove: categories.1,
            });
        }
        edits
    }

    /// Moves a message to `destination`, leaving it in no other mailbox.
    #[must_use]
    pub fn move_to(target: ProviderKey, destination: MailboxId) -> Self {
        Self::MoveTo {
            target,
            destination,
            source: None,
        }
    }

    /// Moves a message out of `source` into `destination`, keeping it wherever else it is
    /// filed (see [`MoveTo`](Self::MoveTo)).
    #[must_use]
    pub fn move_from(target: ProviderKey, source: MailboxId, destination: MailboxId) -> Self {
        Self::MoveTo {
            target,
            destination,
            source: Some(source),
        }
    }

    /// Permanently deletes a message.
    #[must_use]
    pub fn delete(target: ProviderKey) -> Self {
        Self::Delete { target }
    }

    /// The message this edit targets — the resource it serializes on in the outbox.
    #[must_use]
    pub fn target(&self) -> &ProviderKey {
        match self {
            Self::SetKeywords { target, .. }
            | Self::SetMailboxes { target, .. }
            | Self::SetCategories { target, .. }
            | Self::MoveTo { target, .. }
            | Self::Delete { target } => target,
        }
    }
}

/// Whether `label` is among `remove`; a category by its name ignoring case, as the providers
/// match it.
fn is_removed(label: &LabelId, remove: &BTreeSet<LabelId>) -> bool {
    match label {
        LabelId::Category(category) => remove.iter().any(
            |gone| matches!(gone, LabelId::Category(other) if category.same_name(other.as_str())),
        ),
        _ => remove.contains(label),
    }
}

/// The add or the remove half of an edit being split by axis.
fn side<T>(pair: &mut (BTreeSet<T>, BTreeSet<T>), adding: bool) -> &mut BTreeSet<T> {
    if adding { &mut pair.0 } else { &mut pair.1 }
}

/// The result of a successful [`MailEdit`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailEditReceipt {
    /// The provider key the outbox records as resolved. The edited message's key —
    /// for a move that is the key it was moved from ([`moved_key`](Self::moved_key) is the
    /// one it has now), and for a delete it is the now-removed key (the next snapshot
    /// tombstones it).
    pub message_key: ProviderKey,
    /// The key a moved message has now, where the provider said it or guarantees it: a new one on
    /// IMAP, the same one where ids survive a move. `None` after a move means the adapter does not
    /// know, and a host finds the message by listing the destination. `None` for every other edit.
    pub moved_key: Option<ProviderKey>,
}

impl MailEditReceipt {
    /// Records a successful edit.
    #[must_use]
    pub fn new(message_key: ProviderKey) -> Self {
        Self {
            message_key,
            moved_key: None,
        }
    }

    /// Records the key the moved message has now, or `None` where it is not known.
    #[must_use]
    pub fn with_moved_key(mut self, moved_key: Option<ProviderKey>) -> Self {
        self.moved_key = moved_key;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target() -> ProviderKey {
        ProviderKey::new("imap:v1:u42@INBOX").unwrap()
    }

    #[test]
    fn mark_seen_toggles_the_seen_keyword() {
        let read = MailEdit::mark_seen(target(), true);
        let MailEdit::SetKeywords { add, remove, .. } = &read else {
            panic!("expected SetKeywords");
        };
        assert!(add.contains(&Keyword::system(SystemKeyword::Seen)));
        assert!(remove.is_empty());

        let unread = MailEdit::mark_seen(target(), false);
        let MailEdit::SetKeywords { add, remove, .. } = &unread else {
            panic!("expected SetKeywords");
        };
        assert!(add.is_empty());
        assert!(remove.contains(&Keyword::system(SystemKeyword::Seen)));
    }

    #[test]
    fn set_flagged_toggles_the_flagged_keyword() {
        let flagged = MailEdit::set_flagged(target(), true);
        let MailEdit::SetKeywords { add, .. } = &flagged else {
            panic!("expected SetKeywords");
        };
        assert!(add.contains(&Keyword::system(SystemKeyword::Flagged)));
    }

    #[test]
    fn target_is_the_serialized_resource_for_every_variant() {
        let dest = MailboxId::try_from("Archive").unwrap();
        let edits = [
            MailEdit::mark_seen(target(), true),
            MailEdit::SetMailboxes {
                target: target(),
                add: BTreeSet::from([dest.clone()]),
                remove: BTreeSet::new(),
            },
            MailEdit::SetCategories {
                target: target(),
                add: BTreeSet::new(),
                remove: BTreeSet::from([Category::new("Red").unwrap()]),
            },
            MailEdit::move_to(target(), dest),
            MailEdit::delete(target()),
        ];
        for edit in &edits {
            assert_eq!(edit.target(), &target());
        }
    }

    #[test]
    fn a_change_of_labels_splits_into_one_edit_per_axis() {
        let label = |text: &str| text.parse::<LabelId>().unwrap();
        let add = BTreeSet::from([
            label("keyword:project-x"),
            label("mailbox:Label_1"),
            label("category:Blue"),
            label("category:Both"),
        ]);
        let remove = BTreeSet::from([label("category:Red"), label("category:BOTH")]);
        let category = |name: &str| Category::new(name).unwrap();
        assert_eq!(
            MailEdit::set_labels(&target(), &add, &remove),
            [
                MailEdit::SetKeywords {
                    target: target(),
                    add: BTreeSet::from([Keyword::new("project-x").unwrap()]),
                    remove: BTreeSet::new(),
                },
                MailEdit::SetMailboxes {
                    target: target(),
                    add: BTreeSet::from([MailboxId::try_from("Label_1").unwrap()]),
                    remove: BTreeSet::new(),
                },
                MailEdit::SetCategories {
                    target: target(),
                    add: BTreeSet::from([category("Blue")]),
                    remove: BTreeSet::from([category("BOTH"), category("Red")]),
                },
            ],
        );
        assert_eq!(
            MailEdit::set_labels(&target(), &BTreeSet::new(), &BTreeSet::new()),
            Vec::<MailEdit>::new()
        );
    }

    #[test]
    fn a_move_stored_without_a_source_reads_back_as_a_plain_move() {
        let stored = serde_json::json!({
            "MoveTo": { "target": "imap:v1:u42@INBOX", "destination": "Archive" }
        });
        let edit: MailEdit = serde_json::from_value(stored).unwrap();
        let archive = MailboxId::try_from("Archive").unwrap();
        assert_eq!(edit, MailEdit::move_to(target(), archive.clone()));
        let from = MailEdit::move_from(target(), MailboxId::try_from("INBOX").unwrap(), archive);
        let json = serde_json::to_value(&from).unwrap();
        assert_eq!(json["MoveTo"]["source"], "INBOX");
        assert_eq!(serde_json::from_value::<MailEdit>(json).unwrap(), from);
    }

    #[test]
    fn receipt_carries_the_resolved_key() {
        let receipt = MailEditReceipt::new(target());
        assert_eq!(receipt.message_key, target());
    }
}
