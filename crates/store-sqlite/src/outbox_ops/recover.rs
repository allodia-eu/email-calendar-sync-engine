//! Recording an outcome on an op, and recovering an attempt whose worker is gone.
//!
//! Both decide through `engine_store::record_outcome`, the rule every backend shares, so this
//! file only says how the result lands in a row.

use engine_core::{
    time::UtcDateTime,
    write::{PendingOpKind, PendingOutcome},
};
use engine_store::{
    FenceToken, LeftToDo, PendingOpState, Recorded, Result, awaits_sync, interrupted_outcome,
    is_unproven_send, may_have_gone_out, record_outcome, unproven_send,
};
use rusqlite::{Connection, Transaction};

use super::{
    replaced::{left_to, narrow, replaced},
    row::{
        LoadedOp, load_in_flight_ops, load_waiting, load_waiting_before, store_payload,
        stored_payload,
    },
};
use crate::convert;

/// What a claim puts in `handed_over` for every op but a send: this attempt will record its
/// hand-over there, and has not. No attempt has this token, since a claim bumps it first.
///
/// A send needs no such mark. A build that recorded nothing for it is older than the column, and
/// the migration that added it marked the sends then in flight.
const UNSENT: u64 = 0;

/// Puts op `id` in flight under `token` until `expiry`, its attempt marked [`UNSENT`].
pub(super) fn take(
    tx: &Transaction<'_>,
    id: i64,
    token: FenceToken,
    expiry: UtcDateTime,
) -> Result<()> {
    tx.execute(
        "UPDATE pending_op
            SET token = ?1, state = 'InFlight', lease_expiry = ?2,
                handed_over = CASE WHEN kind = 'MailSubmit' THEN NULL ELSE ?3 END
          WHERE id = ?4",
        (
            convert::generation_to_i64(token.get())?,
            convert::instant_to_text(expiry),
            convert::generation_to_i64(UNSENT)?,
            id,
        ),
    )
    .map_err(convert::backend)?;
    Ok(())
}

impl LoadedOp {
    /// Where `outcome` would leave this op, without writing anything.
    pub(super) fn recorded(&self, outcome: &PendingOutcome, now: UtcDateTime) -> Result<Recorded> {
        record_outcome(self.kind, self.attempts, outcome, now)
    }

    /// What recovering this op's attempt records. A row with no kind is never leased now, but
    /// one an older build left in flight is released as a retryable failure, which parks it
    /// in `Pending` where it holds no resource and the host can withdraw it.
    pub(super) fn interrupted(&self) -> PendingOutcome {
        match self.kind {
            Some(kind) => interrupted_outcome(kind, self.may_have_left()),
            None => PendingOutcome::Failed {
                class: engine_core::error::FailureClass::Retryable,
                retry_after: None,
            },
        }
    }

    /// Whether this op's attempt may have handed its write over: it recorded that it was about to,
    /// or it began under a build that recorded it for a send alone and left no mark ([`UNSENT`]).
    fn may_have_left(&self) -> bool {
        match self.handed_over {
            Some(mark) => mark != UNSENT,
            None => self.kind != Some(PendingOpKind::MailSubmit),
        }
    }

    /// Whether an older build parked this send without saying that nothing was sent.
    fn is_unproven(&self) -> bool {
        is_unproven_send(
            self.kind,
            self.attempts,
            self.failure_class,
            self.detail.as_deref(),
        )
    }

    /// Where this op must be moved before anyone decides about it: a dead attempt to what its
    /// recovery records, an unproven send to where it is held, an op that `left` says a newer one
    /// replaced to withdrawn. `None` if it stands as it is.
    fn overdue(&self, left: &LeftToDo, now: UtcDateTime) -> Result<Option<Recorded>> {
        match self.state {
            PendingOpState::Pending if *left == LeftToDo::Nothing => Ok(Some(replaced(self))),
            PendingOpState::Pending if self.is_unproven() => Ok(Some(unproven_send(self.attempts))),
            PendingOpState::InFlight if self.is_dead(now) => self.recovered(now).map(Some),
            _ => Ok(None),
        }
    }

    /// What the end of this op's attempt leaves, its worker being gone. One that began under an
    /// older build says nothing of the attempts before it.
    fn recovered(&self, now: UtcDateTime) -> Result<Recorded> {
        if self.handed_over.is_none() && self.is_unproven() {
            return Ok(unproven_send(self.attempts.saturating_add(1)));
        }
        self.recorded(&self.interrupted(), now)
    }

    /// This op as a read shows it: as a write path will leave it before deciding, so a host never
    /// sees a send stuck "in flight" under a worker that is gone, nor an op as queued that no claim
    /// will take. The move itself is durable only on a write path; a read runs on a reader
    /// connection.
    pub(super) fn view(&self, conn: &Connection, now: UtcDateTime) -> Result<Recorded> {
        if let Some(recorded) = self.overdue(&left_to(conn, self)?, now)? {
            return Ok(recorded);
        }
        Ok(Recorded {
            state: self.state,
            attempts: self.attempts,
            next_attempt_at: self.next_attempt_at,
            failure_class: self.failure_class,
            detail: self.detail.clone(),
            keeps_hand_over: self.handed_over.is_some(),
        })
    }
}

/// Records `outcome` on `op`: releases the lease, counts the attempt, parks, settles or awaits
/// confirmation as the shared rule says, and drops the hand-over unless the outcome is
/// ambiguous.
pub(super) fn record(
    tx: &Transaction<'_>,
    op: &LoadedOp,
    now: UtcDateTime,
    outcome: &PendingOutcome,
) -> Result<()> {
    write(tx, op, now, op.recorded(outcome, now)?)
}

/// Writes `recorded` to `op`'s row and releases its lease. Where `op` may have gone out, the older
/// ops still waiting on its resource lose what it replaced of them in the same transaction: the
/// store shows a waiting op's change, and would show the older one over the newer.
fn write(tx: &Transaction<'_>, op: &LoadedOp, now: UtcDateTime, recorded: Recorded) -> Result<()> {
    let payload = awaits_sync(
        op.kind,
        op.keyword_edit.is_some(),
        recorded.state,
        recorded.detail.as_deref(),
    )
    .then(|| stored_payload(tx, op.id))
    .transpose()?
    .flatten();
    let gone_out = may_have_gone_out(recorded.state, recorded.detail.as_deref());
    let settled_at = recorded
        .state
        .is_terminal()
        .then(|| convert::instant_to_text(now));
    tx.execute(
        "UPDATE pending_op
            SET state = ?1, lease_expiry = NULL, attempts = ?2, next_attempt_at = ?3,
                failure_class = ?4, detail = ?5,
                handed_over = CASE WHEN ?6 THEN handed_over ELSE NULL END,
                settled_at = ?7
          WHERE id = ?8",
        (
            convert::state_to_text(recorded.state),
            i64::from(recorded.attempts),
            recorded.next_attempt_at.map(convert::instant_to_text),
            recorded.failure_class.map(convert::class_to_text),
            recorded.detail,
            recorded.keeps_hand_over,
            settled_at,
            op.id,
        ),
    )
    .map_err(convert::backend)?;
    if let Some(payload) = payload {
        // Settling dropped it (schema v20).
        store_payload(tx, op.id, &payload)?;
    }
    if recorded.state.is_terminal()
        && let Some(edit) = &op.keyword_edit
    {
        crate::state_edits::settled(tx, &op.account, edit, recorded.state)?;
    }
    if recorded.state == PendingOpState::Cancelled {
        super::host::withdraw_waiting_on(tx, &op.account, convert::op_id_from_i64(op.id)?, now)?;
    }
    if gone_out {
        for mut older in load_waiting_before(tx, op, op.id)? {
            bring_up_to_date(tx, &mut older, now)?;
        }
    }
    Ok(())
}

/// Brings `op` to where it stands before a claim or a host's verb decides about it: recovers a dead
/// attempt, holds a send an older build may have sent, and takes off what a newer op replaced.
/// Says whether its state moved.
pub(super) fn bring_up_to_date(
    tx: &Transaction<'_>,
    op: &mut LoadedOp,
    now: UtcDateTime,
) -> Result<bool> {
    let left = left_to(tx, op)?;
    if let Some(recorded) = op.overdue(&left, now)? {
        let state = recorded.state;
        move_to(tx, op, now, recorded)?;
        op.state = state;
        return Ok(true);
    }
    if let LeftToDo::Part(part) = left {
        narrow(tx, op, part)?;
    }
    Ok(false)
}

/// Recovers `op`'s attempt, whether or not its lease has lapsed.
fn recover(tx: &Transaction<'_>, op: &LoadedOp, now: UtcDateTime) -> Result<()> {
    move_to(tx, op, now, op.recovered(now)?)
}

/// Writes `recorded` and fences a worker of `op` out by bumping the token.
fn move_to(
    tx: &Transaction<'_>,
    op: &LoadedOp,
    now: UtcDateTime,
    recorded: Recorded,
) -> Result<()> {
    tx.execute(
        "UPDATE pending_op SET token = token + 1 WHERE id = ?1",
        [op.id],
    )
    .map_err(convert::backend)?;
    write(tx, op, now, recorded)
}

/// Recovers every attempt of `account` whose lease has lapsed. Every path that decides what
/// to do with an op runs this first, inside its own transaction, so none of them can meet a
/// dead attempt and treat it as live or as runnable.
pub(crate) fn recover_dead(tx: &Transaction<'_>, account: &str, now: UtcDateTime) -> Result<()> {
    for op in load_in_flight_ops(tx, Some(account))? {
        if op.is_dead(now) {
            recover(tx, &op, now)?;
        }
    }
    Ok(())
}

/// Recovers every op left `InFlight`, live lease or not, in one transaction
/// (`Store::recover_interrupted_ops`). Returns how many it recovered.
///
/// It also brings every waiting op up to date, uncounted: an earlier version left the ones a newer
/// op replaced waiting, and shown.
///
/// # Errors
///
/// Returns [`engine_store::StoreError::Backend`] on a backend failure.
pub(crate) fn recover_interrupted(conn: &mut Connection, now: UtcDateTime) -> Result<usize> {
    let tx = super::begin(conn)?;
    let mut recovered = 0;
    for op in load_in_flight_ops(&tx, None)? {
        recover(&tx, &op, now)?;
        recovered += 1;
    }
    for mut op in load_waiting(&tx)? {
        bring_up_to_date(&tx, &mut op, now)?;
    }
    tx.commit().map_err(convert::backend)?;
    Ok(recovered)
}
