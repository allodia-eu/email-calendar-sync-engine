//! v24: `membership.date_utc`, copied from the message a row files.

use rusqlite::Connection;

use super::*;

/// A store at v23 holds memberships with no date. The step copies each message's date onto its
/// mailbox and keyword rows, leaves a message without one `NULL`, and builds the index the
/// mailbox walk needs.
#[test]
fn v24_copies_each_messages_date_onto_its_memberships() {
    let mut conn = Connection::open_in_memory().unwrap();
    run(&mut conn, &MIGRATIONS[..23]).unwrap();
    conn.execute(
        "INSERT INTO sync_scope (scope_key, account, token) VALUES ('s', 'a', 1)",
        [],
    )
    .unwrap();
    for (key, date) in [("dated", Some("2026-01-01T00:00:00Z")), ("undated", None)] {
        conn.execute(
            "INSERT INTO message (scope_key, provider_key, account, date_utc, flags, has_attachment)
             VALUES ('s', ?1, 'a', ?2, 0, 0)",
            (key, date),
        )
        .unwrap();
        for (kind, value) in [("mailbox", "inbox"), ("keyword", "$seen")] {
            conn.execute(
                "INSERT INTO membership (scope_key, provider_key, kind, value)
                 VALUES ('s', ?1, ?2, ?3)",
                (key, kind, value),
            )
            .unwrap();
        }
    }
    conn.execute(
        "INSERT INTO membership (scope_key, provider_key, kind, value)
         VALUES ('s', 'orphan', 'mailbox', 'inbox')",
        [],
    )
    .unwrap();

    migrate(&mut conn).unwrap();

    let held: Vec<(String, Option<String>)> = conn
        .prepare("SELECT provider_key || '/' || kind, date_utc FROM membership ORDER BY 1")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<std::result::Result<_, rusqlite::Error>>()
        .unwrap();
    let dated = Some("2026-01-01T00:00:00Z".to_owned());
    assert_eq!(
        held,
        vec![
            ("dated/keyword".into(), dated.clone()),
            ("dated/mailbox".into(), dated),
            ("orphan/mailbox".into(), None),
            ("undated/keyword".into(), None),
            ("undated/mailbox".into(), None),
        ]
    );
    let index: i64 = conn
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE name = 'membership_mailbox_date'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(index, 1);
}
