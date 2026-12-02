//! The scope rows themselves, last: everything else reads them by their old keys.

use std::collections::BTreeMap;

use engine_store::Result;
use rusqlite::Transaction;

use super::plan::Plan;
use crate::sql;

struct Row {
    old: String,
    token: i64,
    has_cursor: bool,
}

/// Moves each scope to its canonical key and clears its collection tag. Scopes that meet keep
/// the one with a cursor, then the higher fencing token, and the token never goes down. The
/// survivor keeps its own window columns, which may be stale until the healing snapshot
/// re-expands the collection.
pub(super) fn rekey(tx: &Transaction<'_>, plan: &Plan) -> Result<()> {
    let mut groups: BTreeMap<&str, Vec<Row>> = BTreeMap::new();
    for scope in &plan.scopes {
        let row = sql::query_opt(
            tx,
            "SELECT token, cursor IS NOT NULL FROM sync_scope WHERE scope_key = ?1",
            [&scope.old],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, bool>(1)?)),
        )?;
        if let Some((token, has_cursor)) = row {
            groups.entry(&scope.new).or_default().push(Row {
                old: scope.old.clone(),
                token,
                has_cursor,
            });
        }
    }
    for (new, mut rows) in groups {
        rows.sort_by_key(|row| (row.has_cursor, row.token));
        let token = rows.iter().map(|row| row.token).max().unwrap_or_default();
        let survivor = rows.pop().expect("a group holds a row");
        for loser in &rows {
            sql::execute(
                tx,
                "DELETE FROM sync_scope WHERE scope_key = ?1",
                [&loser.old],
            )?;
        }
        // A listing whose tag equals the stored one skips the sync, and the healing snapshot
        // would wait for the calendar to change.
        sql::execute(
            tx,
            "UPDATE sync_scope SET scope_key = ?2, token = ?3, collection_tag = NULL
              WHERE scope_key = ?1",
            (&survivor.old, new, token),
        )?;
    }
    Ok(())
}
