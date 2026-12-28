//! What stands outside the schema version does not stand in the way of a later step.

use super::*;
use crate::mailbox_count;

const HELD: &str = "SELECT scope_key || mailbox || total || unread FROM mailbox_count";

/// SQLite refuses to rename a table onto a name that a trigger uses while that name is gone, so a
/// step that rebuilds a table the usual way needs the triggers of `mailbox_count` out of its way.
#[test]
fn a_step_may_rebuild_the_tables_the_counts_are_kept_from() {
    let mut steps: Vec<Migration> = MIGRATIONS
        .iter()
        .map(|step| Migration {
            sql: step.sql,
            fill: step.fill,
        })
        .collect();
    let mut conn = Connection::open_in_memory().unwrap();
    migrate(&mut conn).unwrap();
    conn.execute_batch(
        "INSERT INTO sync_scope (scope_key, account, token) VALUES ('s', 'a', 1);
         INSERT INTO message (scope_key, provider_key, account, flags, has_attachment)
         VALUES ('s', 'm1', 'a', 0, 0), ('s', 'm2', 'a', 1, 0);
         INSERT INTO membership (scope_key, provider_key, kind, value)
         VALUES ('s', 'm1', 'mailbox', 'inbox'), ('s', 'm2', 'mailbox', 'inbox');",
    )
    .unwrap();
    // The triggers of `membership_date_*` are versioned, so such a step drops those it knows of.
    steps.push(Migration::sql(
        "DROP TRIGGER membership_date_on_insert;
         CREATE TABLE message_new (
             scope_key TEXT NOT NULL, provider_key TEXT NOT NULL, account TEXT NOT NULL,
             date_utc TEXT, flags INTEGER NOT NULL, has_attachment INTEGER NOT NULL,
             PRIMARY KEY (scope_key, provider_key)
         ) STRICT, WITHOUT ROWID;
         INSERT INTO message_new
         SELECT scope_key, provider_key, account, date_utc, flags, has_attachment FROM message
          WHERE provider_key = 'm1';
         DROP TABLE message;
         ALTER TABLE message_new RENAME TO message;",
    ));
    let status = run(&mut conn, &steps).unwrap();
    assert_eq!(status.migrated_from, Some(28));
    // The step is this test's alone, and what an open does after the last one refuses a version
    // this build does not know.
    conn.execute_batch("PRAGMA user_version = 28;").unwrap();
    migrate(&mut conn).unwrap();
    let held: String = conn.query_row(HELD, [], |row| row.get(0)).unwrap();
    assert_eq!(held, "sinbox11", "counted again after the step");
    assert_eq!(mailbox_count::recount(&mut conn).unwrap(), 0);
}
