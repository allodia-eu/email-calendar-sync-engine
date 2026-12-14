//! The state change a queued op makes, which the store shows before the server confirms it.
//!
//! A mark-read, a flag or a label is an op the outbox may hold for a while: until a connection
//! returns, a rate limit lifts, or a retry comes round. What the user sees meanwhile is the change
//! they made, so the store shows it from the moment it is queued. The server stays the authority:
//! the store keeps what the server last reported beside the message and shows it with every
//! queued change applied on top, so a sync updates the server's half, an accepted change joins it,
//! and one the server refuses for good drops out of what is shown.
//!
//! A change names one **axis** of the message's state, a [`MembershipKind`]: its keywords, the
//! mailboxes it is filed in (a Gmail label), or its categories. Each axis is shown on its own, so
//! a change to one never rewrites another.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::{
    ids::{MailboxId, ProviderKey},
    mail::{Category, Keyword},
    search_index::MembershipKind,
};

/// Values a queued op adds to and removes from one axis of one message's state.
///
/// Expressed as a change rather than a result, so several queued changes to one message compose
/// in the order they were queued and each survives whatever the server reports about the values
/// it does not touch. The values are the axis's `membership` values (a keyword's canonical form, a
/// mailbox id, a category's name), which is how the store holds them.
///
/// Its serialized form is what a queued op stores: one written before changes had a
/// [`kind`](Self::kind) reads as a keyword change, which is all it could have been.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateEdit {
    /// The message the change applies to.
    pub key: ProviderKey,
    /// The axis it changes.
    #[serde(default = "keywords_axis")]
    pub kind: MembershipKind,
    /// Values to add.
    pub add: BTreeSet<String>,
    /// Values to remove.
    pub remove: BTreeSet<String>,
}

const fn keywords_axis() -> MembershipKind {
    MembershipKind::Keyword
}

impl StateEdit {
    /// A change to `key`'s keywords that sets `add` and clears `remove`.
    #[must_use]
    pub fn keywords(key: ProviderKey, add: &BTreeSet<Keyword>, remove: &BTreeSet<Keyword>) -> Self {
        let text = |set: &BTreeSet<Keyword>| set.iter().map(|k| k.as_str().to_owned()).collect();
        Self {
            key,
            kind: MembershipKind::Keyword,
            add: text(add),
            remove: text(remove),
        }
    }

    /// A change to the mailboxes `key` is filed in that files it in `add` and takes it out of
    /// `remove`, leaving the rest.
    #[must_use]
    pub fn mailboxes(
        key: ProviderKey,
        add: &BTreeSet<MailboxId>,
        remove: &BTreeSet<MailboxId>,
    ) -> Self {
        let text = |set: &BTreeSet<MailboxId>| set.iter().map(|m| m.as_str().to_owned()).collect();
        Self {
            key,
            kind: MembershipKind::Mailbox,
            add: text(add),
            remove: text(remove),
        }
    }

    /// A change to `key`'s categories that adds `add` and takes off `remove`.
    #[must_use]
    pub fn categories(
        key: ProviderKey,
        add: &BTreeSet<Category>,
        remove: &BTreeSet<Category>,
    ) -> Self {
        let text = |set: &BTreeSet<Category>| set.iter().map(|c| c.as_str().to_owned()).collect();
        Self {
            key,
            kind: MembershipKind::Category,
            add: text(add),
            remove: text(remove),
        }
    }

    /// Applies the change to `values`. Categories match ignoring case, as Graph matches them:
    /// removing `red` takes off `Red`, and adding `RED` to a message carrying `Red` changes
    /// nothing.
    pub fn apply_to(&self, values: &mut BTreeSet<String>) {
        if self.kind == MembershipKind::Category {
            values.retain(|held| {
                !self
                    .remove
                    .iter()
                    .any(|gone| Category::names_match(gone, held))
            });
            for added in &self.add {
                if !values.iter().any(|held| Category::names_match(added, held)) {
                    values.insert(added.clone());
                }
            }
            return;
        }
        for value in &self.remove {
            values.remove(value);
        }
        values.extend(self.add.iter().cloned());
    }

    /// `server` with every change in `edits` applied, in order: what the store shows. Every
    /// edit must be to the same axis; the caller selects them by [`kind`](Self::kind).
    #[must_use]
    pub fn shown<'a>(
        server: &BTreeSet<String>,
        edits: impl IntoIterator<Item = &'a Self>,
    ) -> BTreeSet<String> {
        let mut shown = server.clone();
        for edit in edits {
            edit.apply_to(&mut shown);
        }
        shown
    }
}

#[cfg(test)]
#[path = "write_state_edit_tests.rs"]
mod tests;
