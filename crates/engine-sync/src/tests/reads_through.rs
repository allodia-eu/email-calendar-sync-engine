//! The read half of a store double that wraps a real store: every read is the wrapped store's own.

/// Implements `StoreRead` for `$wrapper<S>` by asking its field `$inner`, except that a wrapper
/// whose `HIDES_ARRIVALS` is `true` fails to say when a message arrived.
macro_rules! reads_through {
    ($wrapper:ident, $inner:tt) => {
        const _: () = {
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
                IndexRowCounts, MailFilter, MailListChanges, MailListGrouping, MailListPage,
                MailListRow, MailListScope, MailOrder, MailPlace, MailSelector, MailboxCounts,
                OccurrenceRow, PendingOpRow, PendingOpState, SchemaStatus, StoreError, StoreRead,
            };
            use serde_json::Value;

            type Result<T> = core::result::Result<T, StoreError>;

            #[async_trait]
            impl<S: StoreRead> StoreRead for $wrapper<S> {
                async fn schema_status(&self) -> Result<SchemaStatus> {
                    self.$inner.schema_status().await
                }

                async fn account_scopes(&self, account: AccountId) -> Result<Vec<SyncScope>> {
                    self.$inner.account_scopes(account).await
                }

                async fn expansion_window(
                    &self,
                    scope: &SyncScope,
                ) -> Result<Option<ExpansionWindow>> {
                    self.$inner.expansion_window(scope).await
                }

                async fn collection_tag(&self, scope: &SyncScope) -> Result<Option<CollectionTag>> {
                    self.$inner.collection_tag(scope).await
                }

                async fn fetch_window(&self, scope: &SyncScope) -> Result<Option<Horizon>> {
                    self.$inner.fetch_window(scope).await
                }

                async fn object_keys(&self, scope: &SyncScope) -> Result<Vec<ProviderKey>> {
                    self.$inner.object_keys(scope).await
                }

                async fn object_payload(
                    &self,
                    scope: &SyncScope,
                    key: &ProviderKey,
                ) -> Result<Option<Value>> {
                    self.$inner.object_payload(scope, key).await
                }

                async fn object_payloads(
                    &self,
                    scope: &SyncScope,
                    keys: &[ProviderKey],
                ) -> Result<Vec<(ProviderKey, Value)>> {
                    self.$inner.object_payloads(scope, keys).await
                }

                async fn mail_arrivals(
                    &self,
                    scope: &SyncScope,
                    keys: &[ProviderKey],
                ) -> Result<BTreeMap<ProviderKey, UtcDateTime>> {
                    if Self::HIDES_ARRIVALS {
                        return Err(StoreError::Backend("disk full".to_owned()));
                    }
                    self.$inner.mail_arrivals(scope, keys).await
                }

                async fn scope_objects(
                    &self,
                    scope: &SyncScope,
                ) -> Result<Vec<(ProviderKey, Value)>> {
                    self.$inner.scope_objects(scope).await
                }

                async fn has_ungrouped_graphed_mail(&self, account: &AccountId) -> Result<bool> {
                    self.$inner.has_ungrouped_graphed_mail(account).await
                }

                async fn list_mail_page(
                    &self,
                    mailboxes: &[(AccountId, MailboxId)],
                    grouping: MailListGrouping,
                    after: Option<&MailPlace>,
                    limit: usize,
                ) -> Result<MailListPage> {
                    self.$inner
                        .list_mail_page(mailboxes, grouping, after, limit)
                        .await
                }

                async fn list_mail_changes(
                    &self,
                    mailboxes: &[(AccountId, MailboxId)],
                    grouping: MailListGrouping,
                    account: &AccountId,
                    keys: &[ProviderKey],
                ) -> Result<MailListChanges> {
                    self.$inner
                        .list_mail_changes(mailboxes, grouping, account, keys)
                        .await
                }

                async fn list_mail_ordered(
                    &self,
                    scope: MailListScope<'_>,
                    filter: Option<MailFilter<'_>>,
                    order: MailOrder,
                    limit: usize,
                ) -> Result<Vec<MailListRow>> {
                    self.$inner
                        .list_mail_ordered(scope, filter, order, limit)
                        .await
                }

                async fn count_mail(
                    &self,
                    scope: MailListScope<'_>,
                    filter: Option<MailFilter<'_>>,
                ) -> Result<usize> {
                    self.$inner.count_mail(scope, filter).await
                }

                async fn list_mail(
                    &self,
                    accounts: &[AccountId],
                    select: MailSelector<'_>,
                    limit: usize,
                ) -> Result<Vec<MailListRow>> {
                    self.$inner.list_mail(accounts, select, limit).await
                }

                async fn oldest_in_mailbox(
                    &self,
                    account: &AccountId,
                    mailbox: &MailboxId,
                ) -> Result<Option<UtcDateTime>> {
                    self.$inner.oldest_in_mailbox(account, mailbox).await
                }

                async fn mailbox_counts(
                    &self,
                    account: &AccountId,
                ) -> Result<BTreeMap<MailboxId, MailboxCounts>> {
                    self.$inner.mailbox_counts(account).await
                }

                async fn mailbox_counts_of(
                    &self,
                    account: &AccountId,
                    mailbox: &MailboxId,
                ) -> Result<MailboxCounts> {
                    self.$inner.mailbox_counts_of(account, mailbox).await
                }

                async fn scope_occurrences(
                    &self,
                    scope: &SyncScope,
                    window: Horizon,
                ) -> Result<Vec<OccurrenceRow>> {
                    self.$inner.scope_occurrences(scope, window).await
                }

                async fn pending_op_state(
                    &self,
                    id: PendingOpId,
                ) -> Result<Option<PendingOpState>> {
                    self.$inner.pending_op_state(id).await
                }

                async fn list_pending_ops(&self, account: AccountId) -> Result<Vec<PendingOpRow>> {
                    self.$inner.list_pending_ops(account).await
                }

                async fn list_waiting_ops(
                    &self,
                    account: AccountId,
                    resource: &ResourceKey,
                ) -> Result<Vec<PendingOpRow>> {
                    self.$inner.list_waiting_ops(account, resource).await
                }

                async fn list_mail_edits(&self, account: AccountId) -> Result<Vec<PendingOpRow>> {
                    self.$inner.list_mail_edits(account).await
                }

                async fn list_unconfirmed_sends(
                    &self,
                    account: AccountId,
                ) -> Result<Vec<PendingOpRow>> {
                    self.$inner.list_unconfirmed_sends(account).await
                }

                async fn index_row_counts(
                    &self,
                    scope: &SyncScope,
                    key: &ProviderKey,
                ) -> Result<IndexRowCounts> {
                    self.$inner.index_row_counts(scope, key).await
                }

                async fn account_labels(&self, account: &AccountId) -> Result<Vec<Label>> {
                    self.$inner.account_labels(account).await
                }

                async fn labels_in_use(&self, account: &AccountId) -> Result<BTreeSet<LabelId>> {
                    self.$inner.labels_in_use(account).await
                }
            }
        };
    };
}
