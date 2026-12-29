//! The [`StoreRead`](crate::StoreRead) query path for `MemStore`: scope and
//! object reads, the mail list, op state, and index-row counts.

use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use engine_core::{
    ids::{AccountId, MailboxId, ProviderKey},
    mail::{Category, Keyword, Label, LabelId},
    search_index::MembershipKind,
    sync::SyncScope,
    time::{ExpansionWindow, Horizon, UtcDateTime},
    version::CollectionTag,
    write::PendingOpId,
};
use serde_json::Value;

use super::{Inner, MemStore, ScopeCell, list_mail::list_mail};
use crate::{
    apply::OccurrenceRow,
    error::Result,
    lease::Clock,
    list_order::{MailFilter, MailListScope, MailOrder},
    list_page::{MailListChanges, MailListGrouping, MailListPage, MailListReader, MailListSource},
    outbox::{PendingOpRow, PendingOpState},
    place::MailPlace,
    read::{IndexRowCounts, MailListRow, MailSelector, MailboxCounts, StoreRead},
    schema_status::SchemaStatus,
    settle::{Recorded, stays_listed},
};

impl<C: Clock> MemStore<C> {
    /// `account`'s ops that `keep` keeps by what a read shows of them, in the order queued.
    fn rows_of(
        &self,
        account: &AccountId,
        keep: impl Fn(&super::OpCell, &Recorded) -> bool,
    ) -> Result<Vec<PendingOpRow>> {
        rows_of(&self.read(), account, self.clock.now(), keep)
    }
}

/// `account`'s ops in `inner` that `keep` keeps by what a read at `now` shows of them, in the order
/// queued.
fn rows_of(
    inner: &Inner,
    account: &AccountId,
    now: UtcDateTime,
    keep: impl Fn(&super::OpCell, &Recorded) -> bool,
) -> Result<Vec<PendingOpRow>> {
    let mut rows = Vec::new();
    for (id, cell) in inner.ops.iter().filter(|(_, op)| op.account == *account) {
        let view = cell.view(now)?;
        if keep(cell, &view) {
            rows.push(PendingOpRow {
                id: *id,
                kind: Some(cell.op.kind),
                idempotency_key: cell.op.idempotency_key.clone(),
                resource_key: cell.op.resource_key.clone(),
                payload: cell.op.payload.clone(),
                state: view.state,
                attempts: view.attempts,
                next_attempt_at: view.next_attempt_at,
                failure_class: view.failure_class,
                detail: view.detail,
            });
        }
    }
    Ok(rows)
}

/// A list's reads, over one locked state.
struct ListSource<'a> {
    inner: &'a Inner,
    now: UtcDateTime,
}

impl MailListSource for ListSource<'_> {
    fn list_mail(
        &self,
        accounts: &[AccountId],
        select: MailSelector<'_>,
        limit: usize,
    ) -> Result<Vec<MailListRow>> {
        Ok(list_mail(self.inner, accounts, select, limit))
    }

    fn list_mail_edits(&self, account: &AccountId) -> Result<Vec<PendingOpRow>> {
        rows_of(self.inner, account, self.now, |cell, view| {
            cell.is_listed_edit(view.state, view.detail.as_deref())
        })
    }

    fn account_scopes(&self, account: &AccountId) -> Result<Vec<SyncScope>> {
        let scopes = self.inner.scopes.keys();
        Ok(scopes
            .filter(|scope| scope.account() == account)
            .cloned()
            .collect())
    }

    fn objects(&self, scope: &SyncScope) -> Result<Vec<Value>> {
        let cell = self.inner.scopes.get(scope);
        Ok(cell.map_or_else(Vec::new, |cell| cell.objects.values().cloned().collect()))
    }
}

#[async_trait]
impl<C: Clock> StoreRead for MemStore<C> {
    async fn schema_status(&self) -> Result<SchemaStatus> {
        // The reference store keeps its rows in memory and reshapes with the code that reads
        // them, so it has no persisted schema to be behind: it is current by construction and
        // never migrates. Reported rather than refused so a host's diagnostics need no special
        // case for which backend it is talking to.
        Ok(SchemaStatus::current(0))
    }

    async fn has_ungrouped_graphed_mail(&self, account: &AccountId) -> Result<bool> {
        let inner = self.read();
        Ok(inner.scopes.iter().any(|(scope, cell)| {
            scope.account() == account
                && cell.messages.iter().any(|(key, row)| {
                    row.thread_id.is_none() && cell.refs.get(key).is_some_and(|ids| !ids.is_empty())
                })
        }))
    }

    async fn account_scopes(&self, account: AccountId) -> Result<Vec<SyncScope>> {
        let inner = self.read();
        let mut scopes: Vec<SyncScope> = inner
            .scopes
            .keys()
            .filter(|scope| scope.account() == &account)
            .cloned()
            .collect();
        scopes.sort();
        Ok(scopes)
    }

    async fn expansion_window(&self, scope: &SyncScope) -> Result<Option<ExpansionWindow>> {
        Ok(self
            .lock()
            .scopes
            .get(scope)
            .and_then(|cell| cell.window.clone()))
    }

    async fn collection_tag(&self, scope: &SyncScope) -> Result<Option<CollectionTag>> {
        Ok(self
            .lock()
            .scopes
            .get(scope)
            .and_then(|cell| cell.collection_tag.clone()))
    }

    async fn fetch_window(&self, scope: &SyncScope) -> Result<Option<Horizon>> {
        Ok(self
            .lock()
            .scopes
            .get(scope)
            .and_then(|cell| cell.fetch_window))
    }

    async fn object_keys(&self, scope: &SyncScope) -> Result<Vec<ProviderKey>> {
        let inner = self.read();
        let mut keys: Vec<ProviderKey> = inner
            .scopes
            .get(scope)
            .map(|c| c.objects.keys().cloned().collect())
            .unwrap_or_default();
        keys.sort();
        Ok(keys)
    }

    async fn object_payload(&self, scope: &SyncScope, key: &ProviderKey) -> Result<Option<Value>> {
        let inner = self.read();
        Ok(inner
            .scopes
            .get(scope)
            .and_then(|c| c.objects.get(key).cloned()))
    }

    async fn object_payloads(
        &self,
        scope: &SyncScope,
        keys: &[ProviderKey],
    ) -> Result<Vec<(ProviderKey, Value)>> {
        let inner = self.read();
        let Some(cell) = inner.scopes.get(scope) else {
            return Ok(Vec::new());
        };
        let wanted: BTreeSet<&ProviderKey> = keys.iter().collect();
        Ok(wanted
            .into_iter()
            .filter_map(|key| Some((key.clone(), cell.objects.get(key)?.clone())))
            .collect())
    }

    async fn mail_arrivals(
        &self,
        scope: &SyncScope,
        keys: &[ProviderKey],
    ) -> Result<BTreeMap<ProviderKey, UtcDateTime>> {
        let inner = self.read();
        let Some(cell) = inner.scopes.get(scope) else {
            return Ok(BTreeMap::new());
        };
        Ok(keys
            .iter()
            .filter_map(|key| Some((key.clone(), cell.messages.get(key)?.date_utc?)))
            .collect())
    }

    async fn scope_objects(&self, scope: &SyncScope) -> Result<Vec<(ProviderKey, Value)>> {
        let inner = self.read();
        let mut objects: Vec<(ProviderKey, Value)> = inner
            .scopes
            .get(scope)
            .map(|c| {
                c.objects
                    .iter()
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect()
            })
            .unwrap_or_default();
        objects.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(objects)
    }

    async fn list_mail(
        &self,
        accounts: &[AccountId],
        select: MailSelector<'_>,
        limit: usize,
    ) -> Result<Vec<MailListRow>> {
        Ok(list_mail(&self.read(), accounts, select, limit))
    }

    async fn list_mail_page(
        &self,
        mailboxes: &[(AccountId, MailboxId)],
        grouping: MailListGrouping,
        after: Option<&MailPlace>,
        limit: usize,
    ) -> Result<MailListPage> {
        let inner = self.read();
        let now = self.clock.now();
        let source = ListSource { inner: &inner, now };
        MailListReader::new(source, mailboxes, grouping)?.page(after, limit)
    }

    async fn list_mail_changes(
        &self,
        mailboxes: &[(AccountId, MailboxId)],
        grouping: MailListGrouping,
        account: &AccountId,
        keys: &[ProviderKey],
    ) -> Result<MailListChanges> {
        let inner = self.read();
        let now = self.clock.now();
        let source = ListSource { inner: &inner, now };
        MailListReader::new(source, mailboxes, grouping)?.of_keys(account, keys)
    }

    async fn list_mail_ordered(
        &self,
        scope: MailListScope<'_>,
        filter: Option<MailFilter<'_>>,
        order: MailOrder,
        limit: usize,
    ) -> Result<Vec<MailListRow>> {
        Ok(super::list_order::list(
            &self.read(),
            scope,
            filter,
            order,
            limit,
        ))
    }

    async fn count_mail(
        &self,
        scope: MailListScope<'_>,
        filter: Option<MailFilter<'_>>,
    ) -> Result<usize> {
        Ok(super::list_order::count(&self.read(), scope, filter))
    }

    async fn oldest_in_mailbox(
        &self,
        account: &AccountId,
        mailbox: &MailboxId,
    ) -> Result<Option<UtcDateTime>> {
        let inner = self.read();
        Ok(inner
            .scopes
            .iter()
            .filter(|(scope, _)| scope.account() == account)
            .flat_map(|(_, cell)| {
                cell.messages
                    .iter()
                    .filter(|(key, _)| mailboxes_of(cell, key).contains(mailbox))
                    .filter_map(|(_, mail)| mail.date_utc)
            })
            .min())
    }

    async fn mailbox_counts(
        &self,
        account: &AccountId,
    ) -> Result<BTreeMap<MailboxId, MailboxCounts>> {
        let inner = self.read();
        let mut counts: BTreeMap<MailboxId, MailboxCounts> = BTreeMap::new();
        for (_, cell) in inner
            .scopes
            .iter()
            .filter(|(scope, _)| scope.account() == account)
        {
            for (key, mail) in &cell.messages {
                for mailbox in mailboxes_of(cell, key) {
                    let entry = counts.entry(mailbox).or_default();
                    entry.total += 1;
                    entry.unread += usize::from(mail.flags.is_unread());
                }
            }
        }
        Ok(counts)
    }

    async fn mailbox_counts_of(
        &self,
        account: &AccountId,
        mailbox: &MailboxId,
    ) -> Result<MailboxCounts> {
        let inner = self.read();
        let mut counts = MailboxCounts::default();
        for (_, cell) in inner
            .scopes
            .iter()
            .filter(|(scope, _)| scope.account() == account)
        {
            for (key, mail) in &cell.messages {
                if mailboxes_of(cell, key).contains(mailbox) {
                    counts.total += 1;
                    counts.unread += usize::from(mail.flags.is_unread());
                }
            }
        }
        Ok(counts)
    }

    async fn scope_occurrences(
        &self,
        scope: &SyncScope,
        window: Horizon,
    ) -> Result<Vec<OccurrenceRow>> {
        let inner = self.read();
        // Occurrences are cleared on tombstone (`remove_derived`), so the stored rows are
        // exactly the live events' — no liveness join needed, as for the mail index.
        let Some(cell) = inner.scopes.get(scope) else {
            return Ok(Vec::new());
        };
        let mut rows: Vec<OccurrenceRow> = cell
            .occurrences
            .values()
            .flatten()
            .filter(|row| window.overlaps(row.start, row.end))
            .cloned()
            .collect();
        rows.sort_by(|a, b| {
            (a.start, a.end, &a.event, a.recurrence_id).cmp(&(
                b.start,
                b.end,
                &b.event,
                b.recurrence_id,
            ))
        });
        Ok(rows)
    }

    async fn pending_op_state(&self, id: PendingOpId) -> Result<Option<PendingOpState>> {
        let now = self.clock.now();
        let inner = self.read();
        inner
            .ops
            .get(&id)
            .map(|cell| Ok(cell.view(now)?.state))
            .transpose()
    }

    async fn list_pending_ops(&self, account: AccountId) -> Result<Vec<PendingOpRow>> {
        self.rows_of(&account, |cell, view| {
            stays_listed(Some(cell.op.kind), view.state)
        })
    }

    async fn list_mail_edits(&self, account: AccountId) -> Result<Vec<PendingOpRow>> {
        let now = self.clock.now();
        let inner = self.read();
        ListSource { inner: &inner, now }.list_mail_edits(&account)
    }

    async fn index_row_counts(
        &self,
        scope: &SyncScope,
        key: &ProviderKey,
    ) -> Result<IndexRowCounts> {
        let inner = self.read();
        let Some(cell) = inner.scopes.get(scope) else {
            return Ok(IndexRowCounts::default());
        };
        Ok(IndexRowCounts {
            fts: usize::from(cell.fts.contains_key(key)),
            occurrences: cell.occurrences.get(key).map_or(0, Vec::len),
            message: usize::from(cell.messages.contains_key(key)),
            addresses: cell.addresses.get(key).map_or(0, Vec::len),
            memberships: cell.memberships.get(key).map_or(0, Vec::len),
            event_index: usize::from(cell.event_index.contains_key(key)),
            participants: cell.participants.get(key).map_or(0, Vec::len),
        })
    }

    async fn account_labels(&self, account: &AccountId) -> Result<Vec<Label>> {
        Ok(self.read().labels.get(account).cloned().unwrap_or_default())
    }

    async fn labels_in_use(&self, account: &AccountId) -> Result<BTreeSet<LabelId>> {
        let inner = self.read();
        let mut in_use = BTreeSet::new();
        for (_, cell) in inner
            .scopes
            .iter()
            .filter(|(scope, _)| scope.account() == account)
        {
            for key in cell.messages.keys() {
                in_use.extend(
                    keywords_of(cell, key)
                        .into_iter()
                        .filter(LabelId::is_label_keyword)
                        .map(LabelId::Keyword),
                );
                in_use.extend(categories_of(cell, key).into_iter().map(LabelId::Category));
            }
        }
        Ok(in_use)
    }
}

/// One message's keywords, out of the junction rows that hold every axis.
pub(super) fn keywords_of(cell: &ScopeCell, key: &ProviderKey) -> Vec<Keyword> {
    cell.memberships
        .get(key)
        .into_iter()
        .flatten()
        .filter(|row| row.kind == MembershipKind::Keyword)
        .filter_map(|row| Keyword::new(row.value.as_str()).ok())
        .collect()
}

/// One message's categories, out of the same junction rows.
pub(super) fn categories_of(cell: &ScopeCell, key: &ProviderKey) -> Vec<Category> {
    cell.memberships
        .get(key)
        .into_iter()
        .flatten()
        .filter(|row| row.kind == MembershipKind::Category)
        .filter_map(|row| Category::new(row.value.as_str()).ok())
        .collect()
}

pub(super) fn mailboxes_of(cell: &ScopeCell, key: &ProviderKey) -> Vec<MailboxId> {
    cell.memberships
        .get(key)
        .into_iter()
        .flatten()
        .filter(|row| row.kind == MembershipKind::Mailbox)
        .filter_map(|row| MailboxId::try_from(row.value.as_str()).ok())
        .collect()
}
