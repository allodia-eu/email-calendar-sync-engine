//! v30: the build that skipped items of a scope it could not read.

use rusqlite::Connection;

use super::*;

/// A scope synced at v29 keeps its cursor and tag and names no build, so none clears it.
#[test]
fn v30_leaves_a_synced_scope_as_it_was_and_names_no_build() {
    let mut conn = Connection::open_in_memory().unwrap();
    run(&mut conn, &MIGRATIONS[..29]).unwrap();
    conn.execute(
        "INSERT INTO sync_scope (scope_key, account, token, cursor, collection_tag)
         VALUES ('s', 'a', 1, 'c1', 'tag-1')",
        [],
    )
    .unwrap();

    run(&mut conn, &MIGRATIONS[..30]).unwrap();

    let kept: bool = conn
        .query_row(
            "SELECT cursor = 'c1' AND collection_tag = 'tag-1' AND unreadable_by IS NULL
             FROM sync_scope",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(kept);
}
