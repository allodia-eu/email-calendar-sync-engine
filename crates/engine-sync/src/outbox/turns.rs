//! Which waiting op of a resource goes next: the queue as the store has it now, read again for each
//! op, because a pass can take minutes and its user may have asked for something else since.
//!
//! A waiting op is withdrawn in these cases alone; [`WithdrawnOp`] tells hosts of them.

use core::time::Duration;
use std::collections::BTreeSet;

use engine_core::{
    ids::AccountId,
    write::{PendingOpId, PendingOpKind, ResourceKey},
};
use engine_store::{ClaimRejection, LeasedPendingOp, Store, StoreError, StoreRead, WorkerId};

pub(super) use super::precedence::Queue;
use super::{claim_waiting, drain_report::WithdrawnOp, mailbox_plan::MailboxChange};
use crate::SyncError;

/// The ops waiting on `resource`, without those in `stuck`, once the ones that a later one
/// withdraws at once are withdrawn; and these.
pub(super) async fn queue_of<S: Store + StoreRead>(
    store: &S,
    account: &AccountId,
    resource: &ResourceKey,
    stuck: &BTreeSet<PendingOpId>,
) -> Result<(Queue, Vec<WithdrawnOp>), StoreError> {
    let rows = store.list_waiting_ops(account.clone(), resource).await?;
    let mut queue = Queue::of(&rows, stuck);
    let mut withdrawn = Vec::new();
    for op in queue.withdraw() {
        // Refused where it was claimed or settled since the read.
        if store
            .cancel_pending_op(account.clone(), op.id)
            .await?
            .is_none()
        {
            withdrawn.push(op);
        }
    }
    Ok((queue, withdrawn))
}

/// Claims op `op` for a driver that makes it now, in the turn its request gives it among the ops
/// waiting on `resource`, waiting out one on its way ([`claim_waiting`]).
///
/// A queue that cannot be read leaves the op its own turn, and a drain to look again.
pub(super) async fn claim_in_turn<S: Store + StoreRead>(
    store: &S,
    account: &AccountId,
    worker: WorkerId,
    ttl: Duration,
    op: PendingOpId,
    resource: &ResourceKey,
) -> Result<Result<LeasedPendingOp, ClaimRejection>, SyncError> {
    let mut tried = None;
    loop {
        let queue = queue_of(store, account, resource, &BTreeSet::new()).await;
        let (turn, withdrew) = queue.map_or((None, false), |(queue, withdrawn)| {
            (queue.turn_of(op), !withdrawn.is_empty())
        });
        // An op on its way at the last try may wait again now, and give this one its turn.
        if tried == Some(turn) && !withdrew {
            return Ok(Err(ClaimRejection::Behind));
        }
        tried = Some(turn);
        match claim_waiting(store, account, worker.clone(), ttl, op, turn).await? {
            Err(ClaimRejection::Behind) => {}
            claim => return Ok(claim),
        }
    }
}

/// The folder changes waiting beside `leased` that `change`, which it carries, takes the place of.
pub(super) async fn folder_changes_replaced<S: StoreRead>(
    store: &S,
    account: &AccountId,
    leased: &LeasedPendingOp,
    change: &MailboxChange,
) -> Result<Vec<(PendingOpId, MailboxChange)>, StoreError> {
    let rows = store
        .list_waiting_ops(account.clone(), &leased.op.resource_key)
        .await?;
    Ok(Queue::of(&rows, &BTreeSet::new()).folder_changes_replaced_by(leased.id, change))
}

/// Withdraws the folder changes `replaced` now that `by` was made, or may have been. One that
/// cannot be withdrawn is left: the folder is no longer where it was seen, so the server is not
/// asked to make it.
pub(super) async fn withdraw_replaced<S: Store>(
    store: &S,
    account: &AccountId,
    replaced: Vec<(PendingOpId, MailboxChange)>,
    by: PendingOpId,
) -> Vec<WithdrawnOp> {
    let mut withdrawn = Vec::new();
    for (id, _) in replaced {
        if let Ok(None) = store.cancel_pending_op(account.clone(), id).await {
            withdrawn.push(WithdrawnOp {
                id,
                kind: PendingOpKind::MailboxEdit,
                by,
            });
        }
    }
    withdrawn
}
