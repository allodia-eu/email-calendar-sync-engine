//! The lease-free outbox reads: one op's state, the account's queue, its sends awaiting
//! confirmation and the ops waiting on one resource.
//!
//! Each shows a dead attempt as its recovery will leave it (`LoadedOp::view`), so a host never
//! sees a send held "in flight" by a worker that is gone.

use engine_core::{
    ids::AccountId,
    time::UtcDateTime,
    write::{IdempotencyKey, PendingOpId, PendingOpKind, ResourceKey},
};
use engine_store::{PendingOpRow, PendingOpState, Recorded, Result, stays_listed};
use rusqlite::{Connection, OptionalExtension, Params};
use serde_json::Value;

use super::row::{LoadedOp, OP_COLUMNS, load_payload, parse_op_row, parse_payload, read_op_row};
use crate::{convert, sql};

/// The current lifecycle state of an op, or `None` if unknown.
///
/// # Errors
///
/// Returns [`engine_store::StoreError::Backend`] on a backend failure.
pub(crate) fn pending_op_state(
    conn: &Connection,
    op_id: PendingOpId,
    now: UtcDateTime,
) -> Result<Option<PendingOpState>> {
    let id = convert::op_id_to_i64(op_id)?;
    let sql = format!("SELECT {OP_COLUMNS} FROM pending_op WHERE id = ?1");
    let raw = conn
        .query_row(&sql, [id], read_op_row)
        .optional()
        .map_err(convert::backend)?;
    match raw {
        Some(raw) => Ok(Some(parse_op_row(raw)?.view(conn, now)?.state)),
        None => Ok(None),
    }
}

/// Every outbox row for `account` that is still the host's concern, in enqueue order: what
/// has not settled, and a send that settled `Failed` (`engine_store::stays_listed`).
///
/// Filtered in SQL rather than after the load: a settled row is kept for ever as the
/// idempotency record, so an account's terminal rows outnumber its outstanding ones by
/// more every write, and a host polls this to draw its outbox. The `WHERE` clause is
/// `stays_listed` over the stored state, and the rows it reads are filtered again by what they
/// show: a dead attempt as its recovery will leave it, a send an earlier version may have sent as
/// held, and an op a newer one replaced as withdrawn, so not at all.
///
/// The payload is joined in the same statement: this runs on a reader beside the writer, and
/// an op the writer settles between two statements has already lost its payload.
///
/// # Errors
///
/// Returns [`engine_store::StoreError::Backend`] on a backend failure.
pub(crate) fn list_pending_ops(
    conn: &Connection,
    account: &AccountId,
    now: UtcDateTime,
) -> Result<Vec<PendingOpRow>> {
    let sql = format!(
        "SELECT {OP_COLUMNS}, p.payload FROM pending_op
           LEFT JOIN pending_op_payload p ON p.op_id = id
          WHERE account = ?1
            AND (state IN ('Pending', 'InFlight', 'NeedsConfirmation')
                 OR (state = 'Failed' AND kind = 'MailSubmit'))
          ORDER BY id"
    );
    rows_of(conn, &sql, [account.as_str()], now, stays_listed)
}

/// `account`'s queued edits and reports of stored messages (`StoreRead::list_mail_edits`).
///
/// Starts from the payloads' own key, which only an outstanding op has, and reads the payload of
/// these kinds alone.
///
/// # Errors
///
/// Returns [`engine_store::StoreError::Backend`] on a backend failure.
pub(crate) fn list_mail_edits(
    conn: &Connection,
    account: &AccountId,
    now: UtcDateTime,
) -> Result<Vec<PendingOpRow>> {
    let sql = format!(
        "SELECT {OP_COLUMNS}, p.payload
           FROM pending_op_payload p CROSS JOIN pending_op ON id = p.op_id
          WHERE account = ?1 AND kind IN ('MailEdit', 'MailReport')
          ORDER BY p.op_id"
    );
    rows_of(conn, &sql, [account.as_str()], now, stays_listed)
}

/// `account`'s ops still waiting on `resource` (`StoreRead::list_waiting_ops`).
///
/// Starts from the payloads' own key, which only an outstanding op has, and reads the payload of
/// no op that is not returned, bar one whose attempt is under way.
///
/// # Errors
///
/// Returns [`engine_store::StoreError::Backend`] on a backend failure.
pub(crate) fn list_waiting_ops(
    conn: &Connection,
    account: &AccountId,
    resource: &ResourceKey,
    now: UtcDateTime,
) -> Result<Vec<PendingOpRow>> {
    let sql = format!(
        "SELECT {OP_COLUMNS}, p.payload
           FROM pending_op_payload p CROSS JOIN pending_op ON id = p.op_id
          WHERE account = ?1 AND resource_key = ?2 AND state IN ('Pending', 'InFlight')
          ORDER BY p.op_id"
    );
    let of = [account.as_str(), resource.as_str()];
    rows_of(conn, &sql, of, now, |_, state| {
        state == PendingOpState::Pending
    })
}

/// The ops `sql` selects, each with its payload last, that `keep` keeps by their kind and the state
/// they show.
fn rows_of(
    conn: &Connection,
    sql: &str,
    of: impl Params,
    now: UtcDateTime,
    keep: impl Fn(Option<PendingOpKind>, PendingOpState) -> bool,
) -> Result<Vec<PendingOpRow>> {
    let stored = sql::query_all(conn, sql, of, |r| {
        Ok((read_op_row(r)?, r.get::<_, Option<String>>(15)?))
    })?;
    let mut rows = Vec::with_capacity(stored.len());
    for (raw, payload) in stored {
        let op = parse_op_row(raw)?;
        let view = op.view(conn, now)?;
        if keep(op.kind, view.state) {
            let payload = parse_payload(op.id, payload)?;
            rows.push(row_of(op, view, payload)?);
        }
    }
    Ok(rows)
}

/// `op` as the host's queue read shows it.
fn row_of(op: LoadedOp, view: Recorded, payload: Value) -> Result<PendingOpRow> {
    Ok(PendingOpRow {
        id: convert::op_id_from_i64(op.id)?,
        kind: op.kind,
        idempotency_key: IdempotencyKey::new(op.idempotency_key).map_err(convert::backend)?,
        resource_key: ResourceKey::new(op.resource_key).map_err(convert::backend)?,
        payload,
        state: view.state,
        attempts: view.attempts,
        next_attempt_at: view.next_attempt_at,
        failure_class: view.failure_class,
        detail: view.detail,
    })
}

/// `account`'s sends awaiting confirmation (`StoreRead::list_unconfirmed_sends`).
///
/// Starts from the payloads' own key, which only an outstanding op has, so neither the settled
/// rows nor the payload of any other op is read.
///
/// # Errors
///
/// Returns [`engine_store::StoreError::Backend`] on a backend failure.
pub(crate) fn list_unconfirmed_sends(
    conn: &Connection,
    account: &AccountId,
    now: UtcDateTime,
) -> Result<Vec<PendingOpRow>> {
    let sql = format!(
        "SELECT {OP_COLUMNS} FROM pending_op_payload p CROSS JOIN pending_op ON id = p.op_id
          WHERE account = ?1 AND kind = 'MailSubmit' ORDER BY p.op_id"
    );
    let stored = sql::query_all(conn, &sql, [account.as_str()], read_op_row)?;
    let mut rows = Vec::new();
    for raw in stored {
        let op = parse_op_row(raw)?;
        let view = op.view(conn, now)?;
        if view.state == PendingOpState::NeedsConfirmation {
            let payload = load_payload(conn, op.id)?;
            rows.push(row_of(op, view, payload)?);
        }
    }
    Ok(rows)
}
