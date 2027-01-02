//! The [`Store`] impl for [`SqliteStore`]: the sync writer/lease path and the outbox.
//!
//! Each method is a thin delegation onto a blocking connection call; the SQL and the
//! decisions live in the `*_ops` modules. Split from `lib.rs`, which keeps the store's
//! construction and its shared helpers.

use async_trait::async_trait;
use engine_core::{
    ids::AccountId,
    mail::Label,
    sync::{ObjectKind, SyncObject, SyncScope, SyncState},
    time::ExpansionWindow,
    write::{PendingOp, PendingOpId, PendingOutcome},
};
use engine_store::{
    ApplyBatch, Confirmation, DerivedWrite, LeaseRequest, LeasedPendingOp, MailWatcher, OpLease,
    OpRejection, PendingOpClaim, Result, Store, SyncApplied, SyncClaim, SyncLease,
};
use serde::Serialize;

use crate::{
    Clock, SqliteStore, convert::expiry_after, label_ops, outbox_ops, purge, scope_key, scope_ops,
    scope_ops::OwnedUpdate, scope_renew, window_ops, window_ops::CursorRecord,
};

#[async_trait]
impl<C: Clock> Store for SqliteStore<C> {
    fn watch_mail(&self, watcher: MailWatcher) {
        self.watch.watchers.add(watcher);
    }

    async fn load_sync_state(
        &self,
        _account: AccountId,
        scope: &SyncScope,
    ) -> Result<Option<SyncState>> {
        let (key, reader) = (scope_key(scope), scope.reader_version());
        self.read(move |conn| Ok(window_ops::recorded(conn, &key, reader)?.0))
            .await
    }

    async fn claim_sync_scope(
        &self,
        account: AccountId,
        scope: &SyncScope,
        req: LeaseRequest,
    ) -> Result<SyncClaim> {
        let now = self.clock.now();
        let expiry = expiry_after(now, req.ttl)?;
        let key = scope_key(scope);
        let scope = scope.clone();
        let owner = req.owner;
        self.call(move |conn| scope_ops::claim(conn, account, scope, &key, owner, now, expiry))
            .await
    }

    async fn apply_sync_update<T>(
        &self,
        lease: &SyncLease,
        batch: ApplyBatch<'_, T>,
    ) -> Result<SyncApplied>
    where
        T: SyncObject + Serialize + Send + Sync,
    {
        let key = scope_key(lease.scope());
        let token = lease.token().get();
        let update = OwnedUpdate::from_update(batch.update)?;
        let derived = batch.derived.clone();
        let reconcile = batch.reconcile.to_vec();
        let observations = batch.recipient_observations.to_vec();
        let contact_scope = lease.scope().object_kind() == Some(ObjectKind::ContactCard);
        // `None` (a streaming page) leaves the cursor unchanged.
        let next_state = batch.next_state.map(|s| s.as_str().to_owned());
        let reader_version = lease.scope().reader_version();
        let next_state = next_state.map(|cursor| CursorRecord {
            cursor,
            reader_version,
            collection_tag: batch.collection_tag.map(|tag| tag.as_str().to_owned()),
            fetch_window: batch.fetch_window,
        });
        let pass = crate::state_edits::PassRead {
            observed_from: batch.observed_from,
            ends: batch.ends_pass,
        };
        let now = self.clock.now();
        self.call(move |conn| {
            scope_ops::apply(
                conn,
                &key,
                token,
                &update,
                &derived,
                &reconcile,
                &observations,
                contact_scope,
                next_state.as_ref(),
                pass,
                now,
            )
        })
        .await
    }

    async fn apply_maintenance(&self, lease: &SyncLease, derived: &DerivedWrite) -> Result<()> {
        let key = scope_key(lease.scope());
        let token = lease.token().get();
        let derived = derived.clone();
        let now = self.clock.now();
        self.call(move |conn| scope_ops::maintenance(conn, &key, token, &derived, now))
            .await
    }

    async fn set_expansion_window(
        &self,
        lease: &SyncLease,
        window: &ExpansionWindow,
    ) -> Result<()> {
        let key = scope_key(lease.scope());
        let token = lease.token().get();
        let window = window.clone();
        self.call(move |conn| window_ops::set_expansion_window(conn, &key, token, &window))
            .await
    }

    async fn renew_sync_scope_lease(
        &self,
        lease: &SyncLease,
        ttl: core::time::Duration,
    ) -> Result<()> {
        let expiry = expiry_after(self.clock.now(), ttl)?;
        let key = scope_key(lease.scope());
        let token = lease.token().get();
        self.call(move |conn| scope_renew::renew(conn, &key, token, expiry))
            .await
    }

    async fn release_sync_scope(&self, lease: SyncLease) -> Result<()> {
        let key = scope_key(lease.scope());
        let token = lease.token().get();
        self.call(move |conn| scope_ops::release(conn, &key, token))
            .await
    }

    async fn forget_scope(&self, lease: SyncLease) -> Result<()> {
        let key = scope_key(lease.scope());
        let token = lease.token().get();
        self.call(move |conn| purge::forget_scope(conn, &key, token))
            .await
    }

    async fn abandon_sync_leases(&self) -> Result<usize> {
        self.call(scope_ops::abandon_leases).await
    }

    async fn enqueue_pending_op(&self, account: AccountId, op: PendingOp) -> Result<PendingOpId> {
        self.call(move |conn| outbox_ops::enqueue(conn, &account, &op))
            .await
    }

    async fn claim_pending_ops(
        &self,
        account: AccountId,
        req: LeaseRequest,
        limit: usize,
    ) -> Result<Vec<LeasedPendingOp>> {
        let now = self.clock.now();
        let expiry = expiry_after(now, req.ttl)?;
        let owner = req.owner;
        self.call(move |conn| outbox_ops::claim(conn, &account, &owner, now, expiry, limit))
            .await
    }

    async fn claim_pending_op(
        &self,
        account: AccountId,
        op: PendingOpId,
        req: LeaseRequest,
    ) -> Result<PendingOpClaim> {
        let now = self.clock.now();
        let expiry = expiry_after(now, req.ttl)?;
        self.call(move |conn| outbox_ops::claim_one(conn, &account, op, &req, now, expiry))
            .await
    }

    async fn recover_interrupted_ops(&self) -> Result<usize> {
        let now = self.clock.now();
        self.call(move |conn| outbox_ops::recover_interrupted(conn, now))
            .await
    }

    async fn record_hand_over(&self, lease: &OpLease) -> Result<()> {
        let lease = lease.clone();
        self.call(move |conn| outbox_ops::hand_over(conn, &lease))
            .await
    }

    async fn renew_pending_op_lease(
        &self,
        lease: &OpLease,
        ttl: core::time::Duration,
    ) -> Result<()> {
        let expiry = expiry_after(self.clock.now(), ttl)?;
        let lease = lease.clone();
        self.call(move |conn| outbox_ops::renew(conn, &lease, expiry))
            .await
    }

    async fn mark_pending_op(&self, lease: &OpLease, outcome: PendingOutcome) -> Result<()> {
        let lease = lease.clone();
        let now = self.clock.now();
        self.call(move |conn| outbox_ops::mark(conn, &lease, now, &outcome))
            .await
    }

    async fn cancel_pending_op(
        &self,
        account: AccountId,
        op: PendingOpId,
    ) -> Result<Option<OpRejection>> {
        let now = self.clock.now();
        self.call(move |conn| outbox_ops::cancel(conn, &account, op, now))
            .await
    }

    async fn retry_pending_op_now(
        &self,
        account: AccountId,
        op: PendingOpId,
    ) -> Result<Option<OpRejection>> {
        let now = self.clock.now();
        self.call(move |conn| outbox_ops::retry_now(conn, &account, op, now))
            .await
    }

    async fn confirm_pending_op(
        &self,
        account: AccountId,
        op: PendingOpId,
        confirmation: Confirmation,
    ) -> Result<Option<OpRejection>> {
        let now = self.clock.now();
        self.call(move |conn| outbox_ops::confirm(conn, &account, op, now, confirmation))
            .await
    }

    async fn rewrite_account_label(
        &self,
        account: &AccountId,
        rewrite: &engine_store::LabelRewrite,
    ) -> Result<()> {
        let account = account.clone();
        let rewrite = rewrite.clone();
        self.call(move |conn| label_ops::rewrite(conn, &account, &rewrite))
            .await
    }

    async fn replace_account_labels(&self, account: &AccountId, labels: &[Label]) -> Result<()> {
        let account = account.clone();
        let labels = labels.to_vec();
        self.call(move |conn| label_ops::replace(conn, &account, &labels))
            .await
    }
}
