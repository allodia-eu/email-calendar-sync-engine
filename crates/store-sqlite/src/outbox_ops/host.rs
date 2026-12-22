//! The host's verbs on an op it did not claim: withdraw it, hurry it, confirm it.
//!
//! Each loads the op, brings it up to date first (a dead attempt recovered, a send an older build
//! may have sent held, an op a newer one replaced withdrawn), and only then decides, so a send that
//! may have been handed over is never withdrawn or sent again as if it had not.

use engine_core::{ids::AccountId, time::UtcDateTime, write::PendingOpId};
use engine_store::{
    Confirmation, OpRejection, PendingOpState, Result, is_withdrawable, stays_listed,
};
use rusqlite::{Connection, Transaction};

use super::{
    recover::bring_up_to_date,
    row::{LoadedOp, load_one_op, load_waiting_on},
};
use crate::convert;

/// Runs `act` on `op_id` brought up to date, committing what it wrote when it
/// took effect (`None`).
fn host_verb(
    conn: &mut Connection,
    account: &AccountId,
    op_id: PendingOpId,
    now: UtcDateTime,
    act: impl FnOnce(&Transaction<'_>, &LoadedOp) -> Result<Option<OpRejection>>,
) -> Result<Option<OpRejection>> {
    let id = convert::op_id_to_i64(op_id)?;
    let tx = super::begin(conn)?;
    let Some(mut op) = load_one_op(&tx, account.as_str(), id)? else {
        return Ok(Some(OpRejection::Unknown));
    };
    if bring_up_to_date(&tx, &mut op, now)? {
        op = load_one_op(&tx, account.as_str(), id)?.expect("the op was just loaded");
    }
    let refusal = act(&tx, &op)?;
    // A recovery is committed whatever the verb decided: it is true either way.
    tx.commit().map_err(convert::backend)?;
    Ok(refusal)
}

/// Why hurrying `op` is refused. A send that settled `Failed` is still the host's to act on.
fn refusal(op: &LoadedOp) -> Option<OpRejection> {
    match op.state {
        PendingOpState::Pending => None,
        PendingOpState::InFlight => Some(OpRejection::InFlight),
        PendingOpState::NeedsConfirmation => Some(OpRejection::AwaitingConfirmation),
        PendingOpState::Failed if stays_listed(op.kind, op.state) => None,
        PendingOpState::Succeeded | PendingOpState::Failed | PendingOpState::Cancelled => {
            Some(OpRejection::Settled)
        }
    }
}

/// Makes `op` due at once under a new token, with no hand-over, so a late answer from the
/// attempt that held it cannot settle the next one.
fn rearm(tx: &Transaction<'_>, op: &LoadedOp) -> Result<()> {
    tx.execute(
        "UPDATE pending_op
            SET state = 'Pending', token = token + 1, lease_expiry = NULL,
                next_attempt_at = NULL, handed_over = NULL, detail = NULL
          WHERE id = ?1",
        [op.id],
    )
    .map_err(convert::backend)?;
    Ok(())
}

/// Settles `op` as `Cancelled`, bumping the token so a worker still holding the old lease cannot
/// resolve it. It carries no detail, which tells a withdrawal from an op let go.
fn settle_cancelled(tx: &Transaction<'_>, op: &LoadedOp, now: UtcDateTime) -> Result<()> {
    tx.execute(
        "UPDATE pending_op
            SET state = 'Cancelled', token = token + 1, lease_expiry = NULL,
                next_attempt_at = NULL, handed_over = NULL, detail = NULL, settled_at = ?2
          WHERE id = ?1",
        (op.id, convert::instant_to_text(now)),
    )
    .map_err(convert::backend)?;
    if let Some(edit) = &op.keyword_edit {
        crate::state_edits::settled(tx, &op.account, edit, PendingOpState::Cancelled)?;
    }
    Ok(())
}

/// Withdraws every op of `account` that waits on `id`, however far down the chain: none of them
/// could ever be claimed.
pub(super) fn withdraw_waiting_on(
    tx: &Transaction<'_>,
    account: &str,
    id: PendingOpId,
    now: UtcDateTime,
) -> Result<()> {
    let mut gone = vec![id];
    while let Some(id) = gone.pop() {
        for waiting in load_waiting_on(tx, account, id)? {
            settle_cancelled(tx, &waiting, now)?;
            gone.push(convert::op_id_from_i64(waiting.id)?);
        }
    }
    Ok(())
}

/// Withdraws an op the host may withdraw (`engine_store::is_withdrawable`) as `Cancelled`, and
/// with it every op that waits on it.
///
/// # Errors
///
/// Returns [`engine_store::StoreError::Backend`] on a backend failure.
pub(crate) fn cancel(
    conn: &mut Connection,
    account: &AccountId,
    op_id: PendingOpId,
    now: UtcDateTime,
) -> Result<Option<OpRejection>> {
    let withdraw = |tx: &Transaction<'_>, op: &LoadedOp| {
        if !is_withdrawable(op.kind, op.state) {
            return Ok(refusal(op));
        }
        settle_cancelled(tx, op, now)?;
        withdraw_waiting_on(tx, account.as_str(), op_id, now)?;
        Ok(None)
    };
    super::durably(conn, |conn| host_verb(conn, account, op_id, now, withdraw))
}

/// Clears a queued op's backoff, or sends a send that settled `Failed` again.
///
/// # Errors
///
/// Returns [`engine_store::StoreError::Backend`] on a backend failure.
pub(crate) fn retry_now(
    conn: &mut Connection,
    account: &AccountId,
    op_id: PendingOpId,
    now: UtcDateTime,
) -> Result<Option<OpRejection>> {
    host_verb(conn, account, op_id, now, |tx, op| {
        if let Some(refused) = refusal(op) {
            return Ok(Some(refused));
        }
        if op.state == PendingOpState::Failed {
            rearm(tx, op)?;
            return Ok(None);
        }
        // The attempt count stays: one more attempt now, not a fresh bound.
        tx.execute(
            "UPDATE pending_op SET next_attempt_at = NULL WHERE id = ?1",
            [op.id],
        )
        .map_err(convert::backend)?;
        Ok(None)
    })
}

/// Resolves a send awaiting confirmation with what the host learned.
///
/// # Errors
///
/// Returns [`engine_store::StoreError::Backend`] on a backend failure.
pub(crate) fn confirm(
    conn: &mut Connection,
    account: &AccountId,
    op_id: PendingOpId,
    now: UtcDateTime,
    confirmation: Confirmation,
) -> Result<Option<OpRejection>> {
    host_verb(conn, account, op_id, now, |tx, op| {
        match op.state {
            PendingOpState::NeedsConfirmation => {}
            PendingOpState::InFlight => return Ok(Some(OpRejection::InFlight)),
            _ => return Ok(Some(OpRejection::NotAwaitingConfirmation)),
        }
        match confirmation {
            Confirmation::Delivered => {
                tx.execute(
                    "UPDATE pending_op
                        SET state = 'Succeeded', token = token + 1, handed_over = NULL
                      WHERE id = ?1",
                    [op.id],
                )
                .map_err(convert::backend)?;
            }
            Confirmation::NotDelivered => rearm(tx, op)?,
        }
        Ok(None)
    })
}
