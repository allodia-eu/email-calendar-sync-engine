//! The two ways into the reference store's state, and the report of what a write changed.
//!
//! [`MemStore::read`] cannot change anything, so every change goes through [`MemStore::lock`],
//! whose guard compares the mail rows before and after: no write path reports for itself.

use std::{
    collections::{BTreeMap, BTreeSet},
    ops::{Deref, DerefMut},
    sync::MutexGuard,
};

use engine_core::{
    ids::{AccountId, ProviderKey},
    search_index::{MailRow, MembershipRow},
    sync::{ObjectKind, SyncScope},
    write::{PendingOpId, ResourceKey},
};

use super::{Inner, MemStore};
use crate::watch::{MailChangeLog, MailWatchers};

impl<C> MemStore<C> {
    /// The state, to read.
    pub(super) fn read(&self) -> Reading<'_> {
        Reading(self.inner.lock().expect("store mutex poisoned"))
    }

    /// The state, to change. The watchers are told once the guard is dropped and the state free.
    pub(super) fn lock(&self) -> Writing<'_> {
        let inner = self.inner.lock().expect("store mutex poisoned");
        let before = (!self.watchers.is_empty()).then(|| MailRows::of(&inner));
        Writing {
            inner: Some(inner),
            before,
            watchers: &self.watchers,
        }
    }
}

/// Shared access to the state.
pub(super) struct Reading<'a>(MutexGuard<'a, Inner>);

impl Deref for Reading<'_> {
    type Target = Inner;

    fn deref(&self) -> &Inner {
        &self.0
    }
}

/// Access to change the state.
pub(super) struct Writing<'a> {
    /// `Some` until the guard is dropped.
    inner: Option<MutexGuard<'a, Inner>>,
    /// The mail rows as they were, where somebody watches.
    before: Option<MailRows>,
    watchers: &'a MailWatchers,
}

impl Deref for Writing<'_> {
    type Target = Inner;

    fn deref(&self) -> &Inner {
        self.inner.as_ref().expect("held until dropped")
    }
}

impl DerefMut for Writing<'_> {
    fn deref_mut(&mut self) -> &mut Inner {
        self.inner.as_mut().expect("held until dropped")
    }
}

impl Drop for Writing<'_> {
    fn drop(&mut self) {
        let (Some(inner), Some(before)) = (self.inner.take(), self.before.take()) else {
            return;
        };
        let mut changed = before.changes_to(&MailRows::of(&inner));
        drop(inner);
        self.watchers.tell(&changed.take());
    }
}

/// What a list of mail is read from: the messages, per scope that holds them, and the edits still
/// to be followed.
#[derive(Default)]
struct MailRows {
    messages: BTreeMap<(SyncScope, ProviderKey), MailRow>,
    memberships: BTreeMap<(SyncScope, ProviderKey), Vec<MembershipRow>>,
    /// The edits a list has yet to follow, each by its message.
    edits: BTreeSet<(AccountId, ResourceKey, PendingOpId)>,
}

impl MailRows {
    fn of(inner: &Inner) -> Self {
        let mut rows = Self::default();
        for (scope, cell) in &inner.scopes {
            if scope.object_kind() != Some(ObjectKind::Message) {
                continue;
            }
            let at = |key: &ProviderKey| (scope.clone(), key.clone());
            let messages = cell.messages.iter();
            rows.messages
                .extend(messages.map(|(key, row)| (at(key), row.clone())));
            let memberships = cell.memberships.iter();
            rows.memberships
                .extend(memberships.map(|(key, filed)| (at(key), filed.clone())));
        }
        let edits = inner.ops.iter();
        rows.edits = edits
            .filter(|(_, op)| op.is_listed_edit(op.state, op.detail.as_deref()))
            .map(|(id, op)| (op.account.clone(), op.op.resource_key.clone(), *id))
            .collect();
        rows
    }

    fn changes_to(&self, after: &Self) -> MailChangeLog {
        let mut log = MailChangeLog::default();
        note_differences(&self.messages, &after.messages, &mut log);
        note_differences(&self.memberships, &after.memberships, &mut log);
        for (account, resource, _) in self.edits.symmetric_difference(&after.edits) {
            if let Some(key) = resource.message() {
                log.note(account, key);
            }
        }
        log
    }
}

/// Records in `log` every message whose entry is not the same in both.
fn note_differences<R: PartialEq>(
    before: &BTreeMap<(SyncScope, ProviderKey), R>,
    after: &BTreeMap<(SyncScope, ProviderKey), R>,
    log: &mut MailChangeLog,
) {
    for at @ (scope, key) in before.keys().chain(after.keys()) {
        if before.get(at) != after.get(at) {
            log.note(scope.account(), key.as_str());
        }
    }
}
