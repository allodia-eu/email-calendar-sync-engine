//! v29: `message_unread`, the index of the unread mail.

use rusqlite::Connection;

use super::*;

/// The step indexes the mail a v28 store holds, and leaves the index alone when run again over a
/// store that already has it.
#[test]
fn v29_indexes_the_mail_a_store_holds_and_runs_again_over_it() {
    let mut conn = Connection::open_in_memory().unwrap();
    run(&mut conn, &MIGRATIONS[..28]).unwrap();
    for (key, flags) in [("unread", 0), ("read", 1), ("flagged", 2), ("draft", 4)] {
        conn.execute(
            "INSERT INTO message (scope_key, provider_key, account, flags, has_attachment)
             VALUES ('s', ?1, 'a', ?2, 0)",
            (key, flags),
        )
        .unwrap();
    }
    let indexed = |conn: &Connection| -> Vec<String> {
        conn.prepare(
            "SELECT provider_key FROM message INDEXED BY message_unread
              WHERE (flags & 5) = 0 ORDER BY provider_key",
        )
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
    };
    run(&mut conn, &MIGRATIONS[..29]).unwrap();
    assert_eq!(indexed(&conn), ["flagged", "unread"]);
    conn.pragma_update(None, "user_version", 28).unwrap();
    run(&mut conn, &MIGRATIONS[..29]).unwrap();
    assert_eq!(indexed(&conn), ["flagged", "unread"]);
}
