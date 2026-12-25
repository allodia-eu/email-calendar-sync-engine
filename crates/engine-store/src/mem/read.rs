//! The [`StoreRead`](crate::StoreRead) query path for `MemStore`: scope and
//! object reads, the mail list, op state, and index-row counts.

use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
};

use async_trait::async_trait;
use engine_core::{
    ids::{AccountId, MailboxId, ProviderKey, ThreadId},
    mail::{Category, Keyword, Label, LabelId},
    search_index::{MailRow, MembershipKind},
    sync::SyncScope,
    time::{ExpansionWindow, Horizon, UtcDateTime},
    version::CollectionTag,
    write::PendingOpId,
};
use serde_json::Value;

use super::{MemStore, ScopeCell};
use crate::{
    apply::OccurrenceRow,
    error::Result,
    lease::Clock,
    list_order::{MailFilter, MailListScope, MailOrder},
    outbox::{PendingOpRow, PendingOpState},
    read::{IndexRowCounts, MailListRow, MailSelector, MailboxCounts, StoreRead},
    schema_status::SchemaStatus,
    settle::stays_listed,
};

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
        let inner = self.lock();
        Ok(inner.scopes.iter().any(|(scope, cell)| {
            scope.account() == account
                && cell.messages.iter().any(|(key, row)| {
                    row.thread_id.is_none() && cell.refs.get(key).is_some_and(|ids| !ids.is_empty())
                })
        }))
    }

    async fn account_scopes(&self, account: AccountId) -> Result<Vec<SyncScope>> {
        let inner = self.lock();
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
        let inner = self.lock();
        let mut keys: Vec<ProviderKey> = inner
            .scopes
            .get(scope)
            .map(|c| c.objects.keys().cloned().collect())
            .unwrap_or_default();
        keys.sort();
        Ok(keys)
    }

    async fn object_payload(&self, scope: &SyncScope, key: &ProviderKey) -> Result<Option<Value>> {
        let inner = self.lock();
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
        let inner = self.lock();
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
        let inner = self.lock();
        let Some(cell) = inner.scopes.get(scope) else {
            return Ok(BTreeMap::new());
        };
        Ok(keys
            .iter()
            .filter_map(|key| Some((key.clone(), cell.messages.get(key)?.date_utc?)))
            .collect())
    }

    async fn scope_objects(&self, scope: &SyncScope) -> Result<Vec<(ProviderKey, Value)>> {
        let inner = self.lock();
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
        let wanted: BTreeSet<&AccountId> = accounts.iter().collect();
        let inner = self.lock();
        // The reference store has no index to seek into, so it scans every scope of every named
        // account and orders in memory. What it pins is the *answer*; a backend that stores an
        // ordered index on the date column reads only the rows it returns.
        let mut rows: Vec<(&SyncScope, MailListRow)> = Vec::new();
        for (scope, cell) in &inner.scopes {
            if !wanted.contains(scope.account()) {
                continue;
            }
            // Mail rows are cleared on tombstone (`remove_derived`), so the stored ones are
            // exactly the scope's live mail objects — no separate liveness join needed.
            for (key, mail) in &cell.messages {
                if !selects(select, scope.account(), cell, key, mail) {
                    continue;
                }
                rows.push((
                    scope,
                    MailListRow {
                        account: scope.account().clone(),
                        mailboxes: mailboxes_of(cell, key),
                        keywords: keywords_of(cell, key),
                        categories: categories_of(cell, key),
                        mail: mail.clone(),
                    },
                ));
            }
        }
        // Newest first, undated last, ties broken on the row's own identity, descending like the
        // SQLite store's `ORDER` (`date_utc, account, scope_key, provider_key`), so the sequence —
        // and so the window `limit` cuts — is the same on every read of an unchanged store.
        rows.sort_by(|(sa, a), (sb, b)| {
            Reverse((a.mail.date_utc, &a.account, sa, &a.mail.key)).cmp(&Reverse((
                b.mail.date_utc,
                &b.account,
                sb,
                &b.mail.key,
            )))
        });
        let mut rows: Vec<MailListRow> = rows.into_iter().map(|(_, row)| row).collect();
        if let MailSelector::FiledIn(_, after) = select {
            rows.retain(|row| after.is_none_or(|after| row.place() < *after));
            rows.sort_by_key(|row| Reverse(row.place()));
            rows.dedup_by_key(|row| row.place());
        }
        rows.truncate(limit);
        Ok(rows)
    }

    async fn list_mail_ordered(
        &self,
        scope: MailListScope<'_>,
        filter: Option<MailFilter<'_>>,
        order: MailOrder,
        limit: usize,
    ) -> Result<Vec<MailListRow>> {
        Ok(super::list_order::list(
            &self.lock(),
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
        Ok(super::list_order::count(&self.lock(), scope, filter))
    }

    async fn oldest_in_mailbox(
        &self,
        account: &AccountId,
        mailbox: &MailboxId,
    ) -> Result<Option<UtcDateTime>> {
        let inner = self.lock();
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
        let inner = self.lock();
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
        let inner = self.lock();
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
        let inner = self.lock();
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
        let inner = self.lock();
        inner
            .ops
            .get(&id)
            .map(|cell| Ok(cell.view(now)?.state))
            .transpose()
    }

    async fn list_pending_ops(&self, account: AccountId) -> Result<Vec<PendingOpRow>> {
        let now = self.clock.now();
        let inner = self.lock();
        // `ops` is a BTreeMap keyed by id, so this is already enqueue order.
        let mut rows = Vec::new();
        for (id, cell) in &inner.ops {
            if cell.account != account {
                continue;
            }
            let view = cell.view(now)?;
            if !stays_listed(Some(cell.op.kind), view.state) {
                continue;
            }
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
        Ok(rows)
    }

    async fn index_row_counts(
        &self,
        scope: &SyncScope,
        key: &ProviderKey,
    ) -> Result<IndexRowCounts> {
        let inner = self.lock();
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
        Ok(self.lock().labels.get(account).cloned().unwrap_or_default())
    }

    async fn labels_in_use(&self, account: &AccountId) -> Result<BTreeSet<LabelId>> {
        let inner = self.lock();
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

/// Whether one stored row is named by `select`. An empty `Threads`/`Keys` slice names nothing,
/// which is what makes "complete these conversations" with no conversations a no-op.
fn selects(
    select: MailSelector<'_>,
    account: &AccountId,
    cell: &ScopeCell,
    key: &ProviderKey,
    mail: &MailRow,
) -> bool {
    match select {
        MailSelector::Newest => true,
        MailSelector::Threads(threads) => mail
            .thread_id
            .as_ref()
            .is_some_and(|id: &ThreadId| threads.contains(id)),
        MailSelector::Keys(keys) => keys.contains(key),
        MailSelector::Mailbox {
            mailbox,
            since,
            until,
        } => {
            mail.date_utc
                .is_some_and(|date| since <= date && date < until)
                && mailboxes_of(cell, key).contains(mailbox)
        }
        MailSelector::FiledIn(pairs, _) => mailboxes_of(cell, key)
            .iter()
            .any(|mailbox| pairs.iter().any(|(a, m)| a == account && m == mailbox)),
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
