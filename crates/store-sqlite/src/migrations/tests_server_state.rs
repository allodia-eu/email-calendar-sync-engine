//! v27: `server_state`, the server's last word on each axis of a message with a queued change.

use rusqlite::Connection;

use super::*;

fn server_state(conn: &Connection) -> Vec<(String, String, String, String)> {
    let mut stmt = conn
        .prepare("SELECT account, provider_key, kind, vals FROM server_state ORDER BY provider_key")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .map(|row| row.unwrap())
        .collect()
}

/// A store at v26 holds the keyword sets of messages with a change queued. The step moves each
/// one across as the keyword axis, and running it again over the moved store changes nothing.
#[test]
fn v27_keeps_each_held_keyword_set_as_the_keyword_axis() {
    let mut conn = Connection::open_in_memory().unwrap();
    run(&mut conn, &MIGRATIONS[..26]).unwrap();
    conn.execute(
        "INSERT INTO server_keywords (account, provider_key, keywords)
         VALUES ('a', 'm1', '[\"$seen\"]'), ('a', 'm2', '[]')",
        [],
    )
    .unwrap();

    run(&mut conn, &MIGRATIONS[..27]).unwrap();
    let moved = vec![
        (
            "a".into(),
            "m1".into(),
            "keyword".into(),
            "[\"$seen\"]".into(),
        ),
        ("a".into(), "m2".into(), "keyword".into(), "[]".into()),
    ];
    assert_eq!(server_state(&conn), moved);
    assert_eq!(table_count(&conn, "server_keywords"), 0);

    conn.pragma_update(None, "user_version", 26).unwrap();
    run(&mut conn, &MIGRATIONS[..27]).unwrap();
    assert_eq!(
        server_state(&conn),
        moved,
        "a second run moves nothing twice"
    );
}

fn table_count(conn: &Connection, name: &str) -> i64 {
    conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        [name],
        |r| r.get(0),
    )
    .unwrap()
}
