//! Which older op goes before a newer one on its resource (`engine_store::will_run`), read from
//! the rows.

use engine_core::{time::UtcDateTime, write::PendingOpId};
use engine_store::{Result, Standing, will_run};
use rusqlite::Transaction;

use super::{
    recover::bring_up_to_date,
    row::{LoadedOp, load_one_op, load_waiting_before},
};
use crate::convert;

fn standing(op: &LoadedOp) -> Standing {
    Standing {
        kind: op.kind,
        state: op.state,
        depends_on: op.depends_on.clone(),
    }
}

/// Whether an op queued before op `turn` on the resource of `op` goes first, each brought up to
/// date before it is asked: one that a newer op has replaced holds nothing.
pub(super) fn is_behind(
    tx: &Transaction<'_>,
    op: &LoadedOp,
    turn: i64,
    now: UtcDateTime,
) -> Result<bool> {
    let mut find = |on: PendingOpId| {
        let on = load_one_op(tx, &op.account, convert::op_id_to_i64(on)?)?;
        Ok(on.as_ref().map(standing))
    };
    for mut older in load_waiting_before(tx, op, turn)? {
        bring_up_to_date(tx, &mut older, now)?;
        if will_run(
            convert::op_id_from_i64(older.id)?,
            &standing(&older),
            &mut find,
        )? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether `op`, one of `account_ops` (in id order), waits and goes before any newer one of its
/// resource.
pub(super) fn holds_its_place_in(account_ops: &[LoadedOp], op: &LoadedOp) -> Result<bool> {
    let mut find = |on: PendingOpId| {
        let on = convert::op_id_to_i64(on)?;
        let found = account_ops.binary_search_by_key(&on, |op| op.id).ok();
        Ok(found.map(|index| standing(&account_ops[index])))
    };
    will_run(convert::op_id_from_i64(op.id)?, &standing(op), &mut find)
}
