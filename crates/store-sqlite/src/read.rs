//! The [`StoreRead`] query path for [`SqliteStore`]: scope and object reads, the mail
//! list, the calendar occurrence range read, op state, and index-row counts.
//!
//! Split from the writer/lease/outbox half in `write.rs`,
//! mirroring how the in-memory reference store separates `mem/read.rs` from `mem/write.rs`.

use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use engine_core::{
    ids::{AccountId, MailboxId, ProviderKey},
    mail::{Label, LabelId},
    sync::SyncScope,
    time::{ExpansionWindow, Horizon, UtcDateTime},
    version::CollectionTag,
    write::{PendingOpId, ResourceKey},
};
use engine_store::{
    Clock, IndexRowCounts, MailFilter, MailListChanges, MailListGrouping, MailListPage,
    MailListRow, MailListScope, MailOrder, MailPlace, MailSelector, MailboxCounts, OccurrenceRow,
    PendingOpRow, PendingOpState, Result, SchemaStatus, StoreRead,
};
use serde_json::Value;

use crate::{
    SqliteStore, arrival,
    convert::scope_key,
    derived_ops, label_ops, mail_ops,
    mail_ops::{list_page, ordered},
    object_ops, outbox_ops, scope_ops,
};

#[async_trait]
impl<C: Clock> StoreRead for SqliteStore<C> {
    async fn schema_status(&self) -> Result<SchemaStatus> {
        // Answered from what `open` recorded rather than by re-reading `user_version`: the
        // version this build *migrated from* exists only in that moment, and re-reading would
        // report the current version as though nothing had moved.
        Ok(self.schema)
    }

    async fn account_scopes(&self, account: AccountId) -> Result<Vec<SyncScope>> {
        self.read(move |conn| scope_ops::account_scopes(conn, &account))
            .await
    }

    async fn expansion_window(&self, scope: &SyncScope) -> Result<Option<ExpansionWindow>> {
        let key = scope_key(scope);
        self.read(move |conn| crate::window_ops::expansion_window(conn, &key))
            .await
    }

    async fn collection_tag(&self, scope: &SyncScope) -> Result<Option<CollectionTag>> {
        let (key, reader) = (scope_key(scope), scope.reader_version());
        self.read(move |conn| Ok(crate::window_ops::recorded(conn, &key, reader)?.1))
            .await
    }

    async fn fetch_window(&self, scope: &SyncScope) -> Result<Option<Horizon>> {
        let key = scope_key(scope);
        self.read(move |conn| crate::window_ops::fetch_window(conn, &key))
            .await
    }

    async fn object_keys(&self, scope: &SyncScope) -> Result<Vec<ProviderKey>> {
        let key = scope_key(scope);
        self.read(move |conn| scope_ops::object_keys(conn, &key))
            .await
    }

    async fn object_payload(&self, scope: &SyncScope, key: &ProviderKey) -> Result<Option<Value>> {
        let scope = scope_key(scope);
        let provider_key = key.as_str().to_owned();
        self.read(move |conn| scope_ops::object_payload(conn, &scope, &provider_key))
            .await
    }

    async fn object_payloads(
        &self,
        scope: &SyncScope,
        keys: &[ProviderKey],
    ) -> Result<Vec<(ProviderKey, Value)>> {
        let scope = scope_key(scope);
        let keys: Vec<String> = keys.iter().map(|key| key.as_str().to_owned()).collect();
        self.read(move |conn| object_ops::object_payloads(conn, &scope, &keys))
            .await
    }

    async fn mail_arrivals(
        &self,
        scope: &SyncScope,
        keys: &[ProviderKey],
    ) -> Result<BTreeMap<ProviderKey, UtcDateTime>> {
        let scope = scope_key(scope);
        let keys: Vec<String> = keys.iter().map(|key| key.as_str().to_owned()).collect();
        self.read(move |conn| arrival::of_keys(conn, &scope, &keys))
            .await
    }

    async fn scope_objects(&self, scope: &SyncScope) -> Result<Vec<(ProviderKey, Value)>> {
        let key = scope_key(scope);
        self.read(move |conn| scope_ops::scope_objects(conn, &key))
            .await
    }

    async fn has_ungrouped_graphed_mail(&self, account: &AccountId) -> Result<bool> {
        let account = account.clone();
        self.read(move |conn| mail_ops::has_ungrouped_graphed_mail(conn, account.as_str()))
            .await
    }

    async fn list_mail(
        &self,
        accounts: &[AccountId],
        select: MailSelector<'_>,
        limit: usize,
    ) -> Result<Vec<MailListRow>> {
        let Some(select) = mail_ops::own(select) else {
            // An empty thread or key list names nothing, so the read is skipped rather than
            // compiled into a statement that cannot match.
            return Ok(Vec::new());
        };
        let accounts = accounts.to_vec();
        self.read(move |conn| mail_ops::list_mail(conn, &accounts, &select, limit))
            .await
    }

    async fn list_mail_page(
        &self,
        mailboxes: &[(AccountId, MailboxId)],
        grouping: MailListGrouping,
        after: Option<&MailPlace>,
        limit: usize,
    ) -> Result<MailListPage> {
        let (mailboxes, after) = (mailboxes.to_vec(), after.cloned());
        let now = self.clock.now();
        self.read(move |conn| {
            list_page::read(conn, now, &mailboxes, grouping, |list| {
                list.page(after.as_ref(), limit)
            })
        })
        .await
    }

    async fn list_mail_changes(
        &self,
        mailboxes: &[(AccountId, MailboxId)],
        grouping: MailListGrouping,
        account: &AccountId,
        keys: &[ProviderKey],
    ) -> Result<MailListChanges> {
        let (mailboxes, account, keys) = (mailboxes.to_vec(), account.clone(), keys.to_vec());
        let now = self.clock.now();
        self.read(move |conn| {
            list_page::read(conn, now, &mailboxes, grouping, |list| {
                list.of_keys(&account, &keys)
            })
        })
        .await
    }

    async fn list_mail_ordered(
        &self,
        scope: MailListScope<'_>,
        filter: Option<MailFilter<'_>>,
        order: MailOrder,
        limit: usize,
    ) -> Result<Vec<MailListRow>> {
        let Some(scope) = ordered::Scope::own(scope) else {
            return Ok(Vec::new());
        };
        let filter = filter.map(ordered::Filter::own);
        self.read(move |conn| ordered::list(conn, &scope, filter.as_ref(), order, limit))
            .await
    }

    async fn count_mail(
        &self,
        scope: MailListScope<'_>,
        filter: Option<MailFilter<'_>>,
    ) -> Result<usize> {
        let Some(scope) = ordered::Scope::own(scope) else {
            return Ok(0);
        };
        let filter = filter.map(ordered::Filter::own);
        self.read(move |conn| ordered::count(conn, &scope, filter.as_ref()))
            .await
    }

    async fn oldest_in_mailbox(
        &self,
        account: &AccountId,
        mailbox: &MailboxId,
    ) -> Result<Option<UtcDateTime>> {
        let account = account.clone();
        let mailbox = mailbox.clone();
        self.read(move |conn| mail_ops::mailbox::oldest_in_mailbox(conn, &account, &mailbox))
            .await
    }

    async fn mailbox_counts(
        &self,
        account: &AccountId,
    ) -> Result<BTreeMap<MailboxId, MailboxCounts>> {
        let account = account.clone();
        self.read(move |conn| mail_ops::mailbox::mailbox_counts(conn, &account))
            .await
    }

    async fn mailbox_counts_of(
        &self,
        account: &AccountId,
        mailbox: &MailboxId,
    ) -> Result<MailboxCounts> {
        let account = account.clone();
        let mailbox = mailbox.clone();
        self.read(move |conn| mail_ops::mailbox::mailbox_counts_of(conn, &account, &mailbox))
            .await
    }

    async fn scope_occurrences(
        &self,
        scope: &SyncScope,
        window: Horizon,
    ) -> Result<Vec<OccurrenceRow>> {
        let key = scope_key(scope);
        self.read(move |conn| derived_ops::scope_occurrences(conn, &key, window))
            .await
    }

    async fn list_pending_ops(&self, account: AccountId) -> Result<Vec<PendingOpRow>> {
        let now = self.clock.now();
        self.read(move |conn| outbox_ops::list_pending_ops(conn, &account, now))
            .await
    }

    async fn list_waiting_ops(
        &self,
        account: AccountId,
        resource: &ResourceKey,
    ) -> Result<Vec<PendingOpRow>> {
        let (now, resource) = (self.clock.now(), resource.clone());
        self.read(move |conn| outbox_ops::list_waiting_ops(conn, &account, &resource, now))
            .await
    }

    async fn list_mail_edits(&self, account: AccountId) -> Result<Vec<PendingOpRow>> {
        let now = self.clock.now();
        self.read(move |conn| outbox_ops::list_mail_edits(conn, &account, now))
            .await
    }

    async fn list_unconfirmed_sends(&self, account: AccountId) -> Result<Vec<PendingOpRow>> {
        let now = self.clock.now();
        self.read(move |conn| outbox_ops::list_unconfirmed_sends(conn, &account, now))
            .await
    }

    async fn pending_op_state(&self, id: PendingOpId) -> Result<Option<PendingOpState>> {
        let now = self.clock.now();
        self.read(move |conn| outbox_ops::pending_op_state(conn, id, now))
            .await
    }

    async fn index_row_counts(
        &self,
        scope: &SyncScope,
        key: &ProviderKey,
    ) -> Result<IndexRowCounts> {
        let scope = scope_key(scope);
        let provider_key = key.as_str().to_owned();
        self.read(move |conn| derived_ops::index_row_counts(conn, &scope, &provider_key))
            .await
    }

    async fn account_labels(&self, account: &AccountId) -> Result<Vec<Label>> {
        let account = account.clone();
        self.read(move |conn| label_ops::listed(conn, &account))
            .await
    }

    async fn labels_in_use(&self, account: &AccountId) -> Result<BTreeSet<LabelId>> {
        let account = account.clone();
        self.read(move |conn| label_ops::in_use(conn, &account))
            .await
    }
}
