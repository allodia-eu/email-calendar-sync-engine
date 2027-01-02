//! The per-scope sync result an adapter returns.

use std::collections::BTreeMap;

use engine_core::{
    calendar::Calendar,
    ids::{AccountId, CalendarId, ProviderKey},
    sync::{JmapDataType, Keyed, SyncObject, SyncScope, SyncState, SyncUpdate},
    version::CollectionTag,
};

use crate::UnreadableItem;

/// The JMAP `(account, data_type)` scope, which the [`Provider`](crate::Provider) scope accessors
/// default to.
pub(crate) fn jmap_scope(account: &AccountId, data_type: JmapDataType) -> SyncScope {
    SyncScope::JmapType {
        account: account.clone(),
        data_type,
    }
}

/// One scope's worth of fetched changes plus the cursor to persist after applying
/// them.
///
/// The [`update`](ScopeSync::update) is a delta or a snapshot (the adapter signals
/// which through [`SyncUpdate`] itself); [`next_cursor`](ScopeSync::next_cursor) is
/// the opaque provider state to advance to. The engine round-trips the cursor
/// without parsing it (`store-and-sync.md`) and carries it straight into the
/// store's `ApplyBatch::next_state`.
///
/// `T` is the scope's normalized object type (a `Mailbox`, `Message`, `Calendar`,
/// or `Event`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeSync<T: SyncObject> {
    /// The normalized changes for the scope (delta or snapshot).
    pub update: SyncUpdate<T>,
    /// The provider cursor to persist once `update` is applied.
    pub next_cursor: SyncState,
    /// Private, so that only [`with_unreadable`](Self::with_unreadable) sets it and `update`
    /// always agrees with it.
    unreadable: Vec<UnreadableItem>,
}

impl<T: SyncObject> ScopeSync<T> {
    /// Pairs an update with the cursor to advance to after applying it.
    #[must_use]
    pub fn new(update: SyncUpdate<T>, next_cursor: SyncState) -> Self {
        Self {
            update,
            next_cursor,
            unreadable: Vec::new(),
        }
    }

    /// Names the entries of the listing that could not be read, and makes the update leave each
    /// of them as the store has it. The one place that rule is written:
    ///
    /// - It is not stored: an object of the update under the same key (a series one of whose
    ///   occurrences could not be read) is taken out, since it would be stored wrong.
    /// - It is not deleted: a snapshot counts it as present.
    /// - One the same delta removes is removed, and is not named.
    ///
    /// A key given more than once is named once, with its first reason. The cursor moves on
    /// regardless, so the entry comes again when it changes on the server or when the scope is
    /// read afresh, which the store brings about when another build opens it (`providers.md`).
    #[must_use]
    pub fn with_unreadable(mut self, items: Vec<UnreadableItem>) -> Self {
        let mut named: BTreeMap<ProviderKey, UnreadableItem> = BTreeMap::new();
        for item in items {
            named.entry(item.key().clone()).or_insert(item);
        }
        match &mut self.update {
            SyncUpdate::Delta {
                changed,
                patched,
                removed,
            } => {
                for key in removed.iter() {
                    named.remove(key);
                }
                changed.retain(|object| !named.contains_key(object.provider_key()));
                patched.retain(|patch| !named.contains_key(patch.provider_key()));
            }
            SyncUpdate::Snapshot { objects, present } => {
                objects.retain(|object| !named.contains_key(object.provider_key()));
                present.extend(named.keys().cloned());
            }
        }
        self.unreadable = named.into_values().collect();
        self
    }

    /// The entries of the listing that could not be read.
    #[must_use]
    pub fn unreadable(&self) -> &[UnreadableItem] {
        &self.unreadable
    }

    /// Whether this result is a full/bounded snapshot (so the store must tombstone
    /// local rows absent from it) rather than a delta.
    #[must_use]
    pub fn is_snapshot(&self) -> bool {
        self.update.is_snapshot()
    }
}

/// The account's calendar list as one pass read it: the list scope's changes, and the
/// [`CollectionTag`] the listing showed for each calendar where the protocol has one (CalDAV).
///
/// The tags are sync bookkeeping, so they travel beside the calendars rather than on them: the
/// engine records one with its calendar's event cursor and skips the calendar while the listing
/// shows the same tag again. A calendar without a tag is asked on every pass.
#[derive(Debug, Clone, PartialEq)]
pub struct CalendarListing {
    /// The calendar list's changes and cursor.
    pub sync: ScopeSync<Calendar>,
    /// Each listed calendar's tag, keyed by its id.
    pub tags: BTreeMap<CalendarId, CollectionTag>,
}

impl From<ScopeSync<Calendar>> for CalendarListing {
    /// A listing without tags, for a protocol whose calendar list carries none.
    fn from(sync: ScopeSync<Calendar>) -> Self {
        Self {
            sync,
            tags: BTreeMap::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use engine_core::{
        ids::{MailboxId, MessageId},
        mail::Message,
        membership::Memberships,
    };

    use super::*;

    fn message(id: &str) -> Message {
        Message::new(
            MessageId::try_from(id).unwrap(),
            Memberships::of_one(MailboxId::try_from("inbox").unwrap()),
        )
    }

    #[test]
    fn snapshot_flag_follows_the_update() {
        let delta: ScopeSync<Message> = ScopeSync::new(
            SyncUpdate::delta(vec![message("m1")], vec![]),
            SyncState::new("s1"),
        );
        assert!(!delta.is_snapshot());
        assert_eq!(delta.next_cursor.as_str(), "s1");

        let snapshot: ScopeSync<Message> = ScopeSync::new(
            SyncUpdate::snapshot(vec![message("m1")], BTreeSet::new()),
            SyncState::new("s2"),
        );
        assert!(snapshot.is_snapshot());
    }

    fn key(id: &str) -> ProviderKey {
        ProviderKey::new(id).unwrap()
    }

    fn unreadable(id: &str) -> UnreadableItem {
        UnreadableItem::new(key(id), &format!("bad {id}"))
    }

    #[test]
    fn an_unreadable_entry_of_a_snapshot_is_present_and_not_stored() {
        let sync = ScopeSync::new(
            SyncUpdate::snapshot(
                vec![message("m1"), message("m2")],
                BTreeSet::from([key("m1"), key("m2")]),
            ),
            SyncState::new("s"),
        )
        .with_unreadable(vec![unreadable("m2"), unreadable("m3"), unreadable("m3")]);
        assert_eq!(sync.unreadable(), [unreadable("m2"), unreadable("m3")]);
        assert_eq!(
            sync.update,
            SyncUpdate::snapshot(
                vec![message("m1")],
                BTreeSet::from([key("m1"), key("m2"), key("m3")]),
            )
        );
    }

    #[test]
    fn an_unreadable_entry_of_a_delta_is_left_alone_unless_it_is_removed() {
        let sync = ScopeSync::new(
            SyncUpdate::delta(vec![message("m1"), message("m2")], vec![key("m3")]),
            SyncState::new("s"),
        )
        .with_unreadable(vec![unreadable("m2"), unreadable("m3")]);
        assert_eq!(sync.unreadable(), [unreadable("m2")]);
        assert_eq!(
            sync.update,
            SyncUpdate::delta(vec![message("m1")], vec![key("m3")])
        );
    }
}
