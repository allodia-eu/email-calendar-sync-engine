//! v28: `account_label`, the labels an account lists.

use rusqlite::Connection;

use super::*;

fn rows(conn: &Connection) -> i64 {
    conn.query_row("SELECT count(*) FROM account_label", [], |r| r.get(0))
        .unwrap()
}

/// The step adds the table to a store at v27 and leaves what it holds alone when run again over
/// a store that already has it.
#[test]
fn v28_adds_the_list_and_runs_again_over_a_store_that_has_it() {
    let mut conn = Connection::open_in_memory().unwrap();
    run(&mut conn, &MIGRATIONS[..27]).unwrap();
    run(&mut conn, &MIGRATIONS[..28]).unwrap();
    assert_eq!(rows(&conn), 0);

    conn.execute(
        "INSERT INTO account_label (account, position, label_id, name)
         VALUES ('a', 0, 'category:Work', 'Work')",
        [],
    )
    .unwrap();
    conn.pragma_update(None, "user_version", 27).unwrap();
    run(&mut conn, &MIGRATIONS[..28]).unwrap();
    assert_eq!(rows(&conn), 1, "a second run keeps the rows");
}
