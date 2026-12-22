//! What a newer op of the same thing leaves of a waiting one (`engine_store::left_after`), read
//! from the rows.

use engine_core::write::{PendingOpKind, StateEdit};
use engine_store::{
    LeftToDo, PendingOpState, Recorded, Result, is_replaceable, left_after, may_have_gone_out,
};
use rusqlite::{Connection, Transaction};

use super::row::LoadedOp;
use crate::{convert, sql};

/// Where an op stands that a newer one replaced: withdrawn, as if its user had taken it back.
pub(super) fn replaced(op: &LoadedOp) -> Recorded {
    Recorded {
        state: PendingOpState::Cancelled,
        attempts: op.attempts,
        next_attempt_at: None,
        failure_class: op.failure_class,
        detail: None,
        keeps_hand_over: false,
    }
}

/// What the newer ops on `op`'s resource leave of it.
///
/// Read when the op is claimed, listed or acted on too, and not only when the newer one settles:
/// an earlier version settled newer ops, and left the older ones waiting.
pub(super) fn left_to(conn: &Connection, op: &LoadedOp) -> Result<LeftToDo> {
    let Some(kind) = op.kind.filter(|kind| is_replaceable(Some(*kind))) else {
        return Ok(LeftToDo::All);
    };
    if op.state != PendingOpState::Pending {
        return Ok(LeftToDo::All);
    }
    let newer = newer_ops(conn, op)?;
    let newer = newer.iter().map(|(kind, change)| (*kind, change.as_ref()));
    Ok(left_after(kind, op.keyword_edit.as_ref(), newer))
}

/// The ops queued after `op` on its resource that may have gone out, oldest first. The `+` keeps
/// the search on the primary key: the account's settled ops, which it holds for ever, are nearly
/// all older than one still waiting.
const NEWER_OPS: &str = "SELECT kind, state, detail, keyword_edit FROM pending_op
      WHERE id > ?1 AND +account = ?2 AND resource_key = ?3
        AND state IN ('Succeeded', 'NeedsConfirmation', 'Cancelled')
      ORDER BY id";

fn newer_ops(conn: &Connection, op: &LoadedOp) -> Result<Vec<(PendingOpKind, Option<StateEdit>)>> {
    let rows = sql::query_all(
        conn,
        NEWER_OPS,
        (op.id, op.account.as_str(), op.resource_key.as_str()),
        |row| {
            Ok((
                row.get::<_, Option<String>>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<String>>(3)?,
            ))
        },
    )?;
    let mut newer = Vec::new();
    for (kind, state, detail, change) in rows {
        let state = convert::parse_state(&state)?;
        let Some(kind) = convert::parse_kind(kind.as_deref())? else {
            continue;
        };
        if may_have_gone_out(state, detail.as_deref()) {
            let change = change
                .map(|json| serde_json::from_str(&json).map_err(convert::backend))
                .transpose()?;
            newer.push((kind, change));
        }
    }
    Ok(newer)
}

/// Narrows `op`'s change to `left`, in its row, as loaded and as shown.
pub(super) fn narrow(tx: &Transaction<'_>, op: &mut LoadedOp, left: StateEdit) -> Result<()> {
    let json = serde_json::to_string(&left).map_err(convert::backend)?;
    sql::execute(
        tx,
        "UPDATE pending_op SET keyword_edit = ?1 WHERE id = ?2",
        (json, op.id),
    )?;
    crate::state_edits::reshow(tx, &op.account, &left)?;
    op.keyword_edit = Some(left);
    Ok(())
}

#[cfg(test)]
mod tests {
    use rusqlite::Connection;

    use super::NEWER_OPS;

    #[test]
    fn looking_for_newer_ops_reads_no_older_ones() {
        let mut conn = Connection::open_in_memory().unwrap();
        crate::migrations::migrate(&mut conn).unwrap();
        let plan: Vec<String> = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {NEWER_OPS}"))
            .unwrap()
            .query_map((1, "acct", "mail:m1"), |row| row.get(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            plan,
            ["SEARCH pending_op USING INTEGER PRIMARY KEY (rowid>?)"]
        );
    }
}
