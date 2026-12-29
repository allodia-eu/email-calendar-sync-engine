//! Loading `pending_op` rows and the predicates a claim decides on.
//!
//! Split from the operations themselves so the SQL that shapes a row lives in one
//! place: every load goes through [`OP_COLUMNS`] and [`parse_op_row`], so a column
//! added to the table is added once.

use engine_core::{
    time::UtcDateTime,
    write::{IdempotencyKey, PendingOp, PendingOpId, PendingOpKind, ResourceKey, StateEdit},
};
use engine_store::{PendingOpState, Result, StoreError};
use rusqlite::{Connection, OptionalExtension, Transaction};
use serde_json::Value;

use crate::{convert, sql};

/// One op loaded for the claim decision, with its envelope fields parsed.
pub(super) struct LoadedOp {
    pub(super) id: i64,
    pub(super) kind: Option<PendingOpKind>,
    pub(super) idempotency_key: String,
    pub(super) resource_key: String,
    pub(super) depends_on: Vec<PendingOpId>,
    pub(super) state: PendingOpState,
    pub(super) token: u64,
    pub(super) lease_expiry: Option<UtcDateTime>,
    pub(super) attempts: u32,
    pub(super) next_attempt_at: Option<UtcDateTime>,
    pub(super) failure_class: Option<engine_core::error::FailureClass>,
    pub(super) detail: Option<String>,
    /// The token of the attempt that recorded handing the message over, while it matters.
    pub(super) handed_over: Option<u64>,
    /// The account the op belongs to.
    pub(super) account: String,
    /// The state change the store shows while the op is unsettled (`pending_op.keyword_edit`, a
    /// column named before changes had axes).
    pub(super) keyword_edit: Option<StateEdit>,
}

impl LoadedOp {
    /// Rebuilds the public [`PendingOp`] envelope to hand back in a lease, with its payload.
    ///
    /// Only ever called for a row a claim accepted, and [`is_runnable`] refuses one
    /// with no kind, so the `expect` cannot fire: a lease is never handed out for an
    /// op nothing can dispatch.
    pub(super) fn to_pending_op(&self, conn: &Connection) -> Result<PendingOp> {
        Ok(PendingOp {
            idempotency_key: IdempotencyKey::new(self.idempotency_key.clone())
                .map_err(convert::backend)?,
            kind: self.kind.expect("a claimed op has a kind"),
            depends_on: self.depends_on.clone(),
            resource_key: ResourceKey::new(self.resource_key.clone()).map_err(convert::backend)?,
            payload: load_payload(conn, self.id)?,
            state_edit: self.keyword_edit.clone(),
        })
    }
}

/// Whether a parked retry's backoff has elapsed. An op with no `next_attempt_at`
/// has never failed and is due immediately.
pub(super) fn is_due(next_attempt_at: Option<UtcDateTime>, now: UtcDateTime) -> bool {
    next_attempt_at.is_none_or(|due| due <= now)
}

/// Whether an op may be leased now: `Pending` and due. A claim recovers a dead attempt
/// before it asks, so an `InFlight` op is never runnable as it stands.
///
/// A row with no kind is never runnable. Those are the rows enqueued before v14, whose
/// payload nothing can be deserialized as; attempting one would mean guessing which
/// provider verb it was. They stay listed so a host can show and withdraw them.
pub(super) fn is_runnable(op: &LoadedOp, now: UtcDateTime) -> bool {
    op.kind.is_some() && op.state == PendingOpState::Pending && is_due(op.next_attempt_at, now)
}

impl LoadedOp {
    /// Whether this op's attempt is gone: `InFlight` under a lease that has lapsed.
    pub(super) fn is_dead(&self, now: UtcDateTime) -> bool {
        self.state == PendingOpState::InFlight && !convert::is_live(self.lease_expiry, now)
    }
}

/// The `SELECT` list every op load shares, in [`LoadedOp`]'s field order.
///
/// The payload is not among them: it is read only where a lease or the queue read hands it out
/// ([`load_payload`]), so deciding about an op never reads its attachments.
pub(super) const OP_COLUMNS: &str = "id, kind, idempotency_key, resource_key, depends_on, \
     state, token, lease_expiry, attempts, next_attempt_at, failure_class, detail, \
     handed_over, account, keyword_edit";

/// Loads one op by id, scoped to `account` so an id from another account reads as
/// absent rather than as someone else's work.
pub(super) fn load_one_op(
    tx: &Transaction<'_>,
    account: &str,
    id: i64,
) -> Result<Option<LoadedOp>> {
    let sql = format!("SELECT {OP_COLUMNS} FROM pending_op WHERE account = ?1 AND id = ?2");
    let raw = tx
        .query_row(&sql, (account, id), read_op_row)
        .optional()
        .map_err(convert::backend)?;
    raw.map(parse_op_row).transpose()
}

/// Loads an account's ops in id order, parsing the stored envelope columns.
pub(super) fn load_account_ops(tx: &Transaction<'_>, account: &str) -> Result<Vec<LoadedOp>> {
    let sql = format!("SELECT {OP_COLUMNS} FROM pending_op WHERE account = ?1 ORDER BY id");
    let mut stmt = tx.prepare(&sql).map_err(convert::backend)?;
    let raws = stmt
        .query_map([account], read_op_row)
        .map_err(convert::backend)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(convert::backend)?;

    raws.into_iter().map(parse_op_row).collect()
}

/// Every op in `InFlight`, of `account` or of every account, in id order. Rides the partial
/// index `pending_op_held_resource`, so it reads the few ops in flight and not the outbox.
pub(super) fn load_in_flight_ops(
    tx: &Transaction<'_>,
    account: Option<&str>,
) -> Result<Vec<LoadedOp>> {
    let sql = format!(
        "SELECT {OP_COLUMNS} FROM pending_op
          WHERE state = 'InFlight' AND (?1 IS NULL OR account = ?1) ORDER BY id"
    );
    let mut stmt = tx.prepare(&sql).map_err(convert::backend)?;
    let raws = stmt
        .query_map([account], read_op_row)
        .map_err(convert::backend)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(convert::backend)?;

    raws.into_iter().map(parse_op_row).collect()
}

/// The ops still waiting on the resource of `op` that were queued before op `turn`, in id order.
///
/// Starts from the payloads' own key, which few ops have, as [`load_waiting`] does:
/// an account's settled ops stay for ever.
pub(super) fn load_waiting_before(
    tx: &Transaction<'_>,
    op: &LoadedOp,
    turn: i64,
) -> Result<Vec<LoadedOp>> {
    let sql = format!(
        "SELECT {OP_COLUMNS} FROM pending_op_payload p CROSS JOIN pending_op ON id = p.op_id
          WHERE p.op_id < ?1 AND account = ?2 AND resource_key = ?3 AND state = 'Pending'
          ORDER BY p.op_id"
    );
    let of = (turn, op.account.as_str(), op.resource_key.as_str());
    let raws = sql::query_all(tx, &sql, of, read_op_row)?;
    raws.into_iter().map(parse_op_row).collect()
}

/// Every op still waiting, of every account, in id order.
pub(super) fn load_waiting(tx: &Transaction<'_>) -> Result<Vec<LoadedOp>> {
    let sql = format!(
        "SELECT {OP_COLUMNS} FROM pending_op_payload p CROSS JOIN pending_op ON id = p.op_id
          WHERE state = 'Pending' ORDER BY p.op_id"
    );
    let raws = sql::query_all(tx, &sql, [], read_op_row)?;
    raws.into_iter().map(parse_op_row).collect()
}

/// `account`'s ops still waiting to run that depend on op `on`.
pub(super) fn load_waiting_on(
    tx: &Transaction<'_>,
    account: &str,
    on: PendingOpId,
) -> Result<Vec<LoadedOp>> {
    let sql = format!(
        "SELECT {OP_COLUMNS} FROM pending_op
          WHERE account = ?1 AND state = 'Pending' AND depends_on != '[]' ORDER BY id"
    );
    let mut stmt = tx.prepare(&sql).map_err(convert::backend)?;
    let raws = stmt
        .query_map([account], read_op_row)
        .map_err(convert::backend)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(convert::backend)?;
    let mut waiting = Vec::new();
    for raw in raws {
        let op = parse_op_row(raw)?;
        if op.depends_on.contains(&on) {
            waiting.push(op);
        }
    }
    Ok(waiting)
}

/// One op row as stored, in [`OP_COLUMNS`] order.
type OpRow = (
    i64,
    Option<String>,
    String,
    String,
    String,
    String,
    i64,
    Option<String>,
    i64,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<i64>,
    String,
    Option<String>,
);

/// Reads an op row's columns without interpreting them.
pub(super) fn read_op_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<OpRow> {
    Ok((
        r.get(0)?,
        r.get(1)?,
        r.get(2)?,
        r.get(3)?,
        r.get(4)?,
        r.get(5)?,
        r.get(6)?,
        r.get(7)?,
        r.get(8)?,
        r.get(9)?,
        r.get(10)?,
        r.get(11)?,
        r.get(12)?,
        r.get(13)?,
        r.get(14)?,
    ))
}

/// Parses a read row's envelope columns into a [`LoadedOp`].
pub(super) fn parse_op_row(raw: OpRow) -> Result<LoadedOp> {
    let (
        id,
        kind,
        idempotency_key,
        resource_key,
        depends_on,
        state,
        token,
        lease_expiry,
        attempts,
        next_attempt_at,
        failure_class,
        detail,
        handed_over,
        account,
        keyword_edit,
    ) = raw;
    Ok(LoadedOp {
        id,
        kind: convert::parse_kind(kind.as_deref())?,
        idempotency_key,
        resource_key,
        depends_on: serde_json::from_str(&depends_on).map_err(convert::backend)?,
        state: convert::parse_state(&state)?,
        token: convert::generation_from_i64(token)?,
        lease_expiry: convert::parse_opt_instant(lease_expiry)?,
        attempts: u32::try_from(attempts).map_err(convert::backend)?,
        next_attempt_at: convert::parse_opt_instant(next_attempt_at)?,
        failure_class: convert::parse_class(failure_class.as_deref())?,
        detail,
        handed_over: handed_over.map(convert::generation_from_i64).transpose()?,
        account,
        keyword_edit: keyword_edit
            .map(|json| serde_json::from_str(&json).map_err(convert::backend))
            .transpose()?,
    })
}

/// The payload of op `id`. An op holds one while something may still dispatch it, which is
/// every op a claim accepts and every op the queue read lists, and while its effect is still to be
/// shown (`engine_store::awaits_sync`).
pub(super) fn load_payload(conn: &Connection, id: i64) -> Result<Value> {
    parse_payload(id, stored_payload(conn, id)?)
}

/// The payload of op `id` as stored, if it has one.
pub(super) fn stored_payload(conn: &Connection, id: i64) -> Result<Option<String>> {
    conn.query_row(
        "SELECT payload FROM pending_op_payload WHERE op_id = ?1",
        [id],
        |r| r.get(0),
    )
    .optional()
    .map_err(convert::backend)
}

/// Stores `payload` beside op `id`, which has none.
pub(super) fn store_payload(tx: &Transaction<'_>, id: i64, payload: &str) -> Result<()> {
    tx.execute(
        "INSERT INTO pending_op_payload (op_id, payload) VALUES (?1, ?2)",
        (id, payload),
    )
    .map_err(convert::backend)?;
    Ok(())
}

/// Decodes the stored payload of op `id`, which an outstanding op always has.
pub(super) fn parse_payload(id: i64, text: Option<String>) -> Result<Value> {
    let text =
        text.ok_or_else(|| StoreError::Backend(format!("outstanding op {id} has no payload")))?;
    serde_json::from_str(&text).map_err(convert::backend)
}

/// Whether every op in `depends_on` has reached terminal success. Scoped to
/// `account`, so a dependency naming another account's op reads as unmet rather than
/// as satisfied by work this account never did.
pub(super) fn dependencies_met(
    tx: &Transaction<'_>,
    account: &str,
    depends_on: &[PendingOpId],
) -> Result<bool> {
    for dep in depends_on {
        let id = convert::op_id_to_i64(*dep)?;
        let state: Option<String> = tx
            .query_row(
                "SELECT state FROM pending_op WHERE account = ?1 AND id = ?2",
                (account, id),
                |r| r.get(0),
            )
            .optional()
            .map_err(convert::backend)?;
        let met = match state {
            Some(text) => convert::parse_state(&text)?.is_success(),
            None => false,
        };
        if !met {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether a **different** op of this account holds `resource` under a live lease.
pub(super) fn resource_held_elsewhere(
    tx: &Transaction<'_>,
    account: &str,
    resource: &str,
    op_id: i64,
    now: UtcDateTime,
) -> Result<bool> {
    let mut stmt = tx
        .prepare(
            "SELECT lease_expiry FROM pending_op
             WHERE account = ?1 AND resource_key = ?2 AND id != ?3 AND state = 'InFlight'",
        )
        .map_err(convert::backend)?;
    let expiries = stmt
        .query_map((account, resource, op_id), |r| {
            r.get::<_, Option<String>>(0)
        })
        .map_err(convert::backend)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(convert::backend)?;
    for expiry in expiries {
        if convert::is_live(convert::parse_opt_instant(expiry)?, now) {
            return Ok(true);
        }
    }
    Ok(false)
}
