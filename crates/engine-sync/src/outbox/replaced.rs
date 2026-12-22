//! A waiting change that a later one to the same thing has replaced.
//!
//! Ops on one thing run in the order they were asked for, and the store takes off an older one what
//! a newer one that went out replaced (`engine_store::left_to_do`). Two cases are left to the
//! drivers, because only the requests tell them, and both are decided while both changes wait:
//!
//! - Folder and label changes share one resource an account, and two to one folder or label do not
//!   run well in turn: a folder change names the place its user saw the folder in, and a rename can
//!   change the id that the later change names. The later one alone is made.
//! - A removal cannot be taken back once made. One that a later change shows to be unwanted, since
//!   it files the message somewhere, is not made.

use core::time::Duration;

use engine_core::{
    ids::AccountId,
    write::{PendingOp, PendingOpKind, StateEdit},
};
use engine_provider::{LabelChange, MailEdit};
use engine_store::{LeasedPendingOp, PendingOpRow, PendingOpState, Store, StoreRead, WorkerId};
use serde::de::DeserializeOwned;

use super::{claim_waiting, mailbox_plan::MailboxChange, unclaimable};
use crate::SyncError;

/// A request whose later ones on the same thing replace it.
pub(super) trait Replaceable: DeserializeOwned {
    /// Whether this request, made after `older`, leaves nothing of it to do.
    fn replaces(&self, older: &Self) -> bool;
}

impl Replaceable for LabelChange {
    /// A name and a colour are apart. A removal outlasts neither, nor they it: whichever was asked
    /// for last stands.
    fn replaces(&self, older: &Self) -> bool {
        self.target().is_some()
            && self.target() == older.target()
            && !matches!(
                (self, older),
                (Self::Rename { .. }, Self::Recolour { .. })
                    | (Self::Recolour { .. }, Self::Rename { .. })
            )
    }
}

impl Replaceable for MailboxChange {
    fn replaces(&self, older: &Self) -> bool {
        self.target().is_some() && self.target() == older.target()
    }
}

/// [`enqueue_and_claim`](super::enqueue_and_claim) for `op`, which carries `change`, withdrawing
/// the waiting ones it replaces in between, so none of them holds it back.
///
/// A store that fails to withdraw one leaves it to the drain, and `op` queued behind it.
pub(super) async fn enqueue_and_claim_replacing<S, C>(
    store: &S,
    account: &AccountId,
    worker: WorkerId,
    ttl: Duration,
    op: PendingOp,
    change: &C,
) -> Result<LeasedPendingOp, SyncError>
where
    S: Store + StoreRead,
    C: Replaceable + Sync,
{
    let kind = op.kind;
    let id = store.enqueue_pending_op(account.clone(), op).await?;
    if let Ok(rows) = store.list_pending_ops(account.clone()).await {
        for row in rows {
            let older = waits(&row) && row.id < id && row.kind == Some(kind);
            if older && request(&row).is_some_and(|older| change.replaces(&older)) {
                let _ = store.cancel_pending_op(account.clone(), row.id).await;
            }
        }
    }
    claim_waiting(store, account, worker, ttl, id)
        .await?
        .map_err(|reason| unclaimable(id, kind, reason))
}

/// Whether the waiting op `row` has been replaced by one queued after it that waits too, as the
/// queue stands now: a pass can take minutes, and its user may have asked for something else since.
pub(super) async fn is_replaced_since<S: StoreRead>(
    store: &S,
    account: &AccountId,
    row: &PendingOpRow,
) -> Result<bool, SyncError> {
    let can_be = match row.kind {
        Some(PendingOpKind::MailboxEdit | PendingOpKind::MailLabelEdit) => true,
        Some(PendingOpKind::MailEdit) => matches!(request(row), Some(MailEdit::Delete { .. })),
        _ => false,
    };
    if !can_be {
        return Ok(false);
    }
    let queue = store.list_pending_ops(account.clone()).await?;
    Ok(queue.iter().any(|later| {
        waits(later)
            && later.id > row.id
            && later.resource_key == row.resource_key
            && match row.kind {
                Some(PendingOpKind::MailboxEdit) => replaces::<MailboxChange>(later, row),
                Some(PendingOpKind::MailLabelEdit) => replaces::<LabelChange>(later, row),
                _ => files_the_message(later),
            }
    }))
}

fn waits(row: &PendingOpRow) -> bool {
    row.state == PendingOpState::Pending
}

/// The request `row` carries, if this build can read it.
fn request<R: DeserializeOwned>(row: &PendingOpRow) -> Option<R> {
    serde_json::from_value(row.payload.clone()).ok()
}

fn replaces<C: Replaceable>(later: &PendingOpRow, older: &PendingOpRow) -> bool {
    later.kind == older.kind
        && request::<C>(later)
            .zip(request(older))
            .is_some_and(|(later, older)| later.replaces(&older))
}

/// Whether `row` puts its message in a mailbox, which nobody asks of one they want removed.
fn files_the_message(row: &PendingOpRow) -> bool {
    match row.kind {
        Some(PendingOpKind::MailReport) => true,
        Some(PendingOpKind::MailEdit) => match request(row) {
            Some(MailEdit::MoveTo { .. }) => true,
            Some(MailEdit::SetMailboxes { add, .. }) => !add.is_empty(),
            _ => false,
        },
        _ => false,
    }
}

/// `edit` as far as it is still to be made: `left` is the change its op carried when it was
/// claimed, which the store narrows by what later edits replaced.
pub(super) fn still_to_make(edit: &MailEdit, left: Option<&StateEdit>) -> MailEdit {
    let mut edit = edit.clone();
    let Some(left) = left else {
        return edit;
    };
    match &mut edit {
        MailEdit::SetKeywords { add, remove, .. } => {
            add.retain(|value| left.add.contains(value.as_str()));
            remove.retain(|value| left.remove.contains(value.as_str()));
        }
        MailEdit::SetMailboxes { add, remove, .. } => {
            add.retain(|value| left.add.contains(value.as_str()));
            remove.retain(|value| left.remove.contains(value.as_str()));
        }
        MailEdit::SetCategories { add, remove, .. } => {
            add.retain(|value| left.add.contains(value.as_str()));
            remove.retain(|value| left.remove.contains(value.as_str()));
        }
        MailEdit::MoveTo { .. } | MailEdit::Delete { .. } => {}
    }
    edit
}
