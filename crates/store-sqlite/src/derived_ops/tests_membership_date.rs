//! `membership.date_utc` is a copy of `message.date_utc` the triggers of v24 keep; whatever path
//! writes either table, the two agree.

use std::collections::BTreeSet;

use engine_core::{
    ids::ProviderKey,
    mail::{Importance, Keyword, MailFlags, SystemKeyword},
    search_index::{MailRow, MailStateRow, MembershipKind},
    version::RevisionTokens,
    write::StateEdit,
};
use rusqlite::Connection;

use super::{
    delete_derived_rows,
    mail::{apply_state_change, upsert_message},
    replace_kind,
};

fn mail(key: &str, date: &str) -> MailRow {
    MailRow {
        key: ProviderKey::new(key).unwrap(),
        thread_id: None,
        message_id: None,
        date_utc: Some(date.parse().unwrap()),
        flags: MailFlags::default(),
        has_attachment: false,
        importance: Importance::Normal,
        size_octets: None,
        from_name: None,
        from_addr: None,
        subject: None,
        preview: None,
        revisions: RevisionTokens::default(),
        last_modified: None,
    }
}

fn disagreeing(conn: &Connection) -> i64 {
    conn.query_row(
        "SELECT count(*) FROM membership m JOIN message s USING (scope_key, provider_key)
          WHERE m.date_utc IS NOT s.date_utc",
        [],
        |row| row.get(0),
    )
    .unwrap()
}

fn dated(conn: &Connection) -> i64 {
    conn.query_row(
        "SELECT count(*) FROM membership WHERE date_utc IS NOT NULL",
        [],
        |row| row.get(0),
    )
    .unwrap()
}

fn open() -> Connection {
    let mut conn = Connection::open_in_memory().unwrap();
    crate::migrations::migrate(&mut conn).unwrap();
    conn.execute(
        "INSERT INTO sync_scope (scope_key, account, token) VALUES ('s', 'a', 1)",
        [],
    )
    .unwrap();
    conn
}

/// A mixed sequence through the real write paths leaves no membership with a date its message
/// does not have.
#[test]
fn every_write_path_leaves_the_dates_in_agreement() {
    let mut conn = open();
    let tx = conn.transaction().unwrap();
    let now = "2026-04-01T00:00:00Z".parse().unwrap();
    let inbox = [String::from("inbox")];
    let both = [String::from("inbox"), String::from("work")];

    // A sync upsert, memberships after the message and before it.
    upsert_message(&tx, "s", "a", &mail("m1", "2026-01-01T00:00:00Z"), now, now).unwrap();
    replace_kind(&tx, "s", "m1", MembershipKind::Mailbox, &inbox).unwrap();
    replace_kind(&tx, "s", "m2", MembershipKind::Mailbox, &inbox).unwrap();
    upsert_message(&tx, "s", "a", &mail("m2", "2026-01-02T00:00:00Z"), now, now).unwrap();
    assert_eq!(disagreeing(&tx), 0);
    assert_eq!(dated(&tx), 2);

    // A move that files the message in a second mailbox, with its keywords replaced.
    let state = |mailboxes: &[String]| MailStateRow {
        key: ProviderKey::new("m1").unwrap(),
        flags: MailFlags::default(),
        keywords: vec!["$seen".to_owned()],
        mailboxes: Some(mailboxes.to_vec()),
        categories: None,
        revisions: RevisionTokens::default(),
        last_modified: None,
    };
    apply_state_change(&tx, "s", &state(&both)).unwrap();
    assert_eq!(disagreeing(&tx), 0);
    assert_eq!(dated(&tx), 4, "the new mailbox and keyword rows are dated");
    apply_state_change(&tx, "s", &state(&["work".to_owned()])).unwrap();
    assert_eq!(disagreeing(&tx), 0);

    // A date change.
    upsert_message(&tx, "s", "a", &mail("m1", "2026-03-01T00:00:00Z"), now, now).unwrap();
    assert_eq!(disagreeing(&tx), 0);
    // A message read again without its date, and one stored without one.
    let mut undated = mail("m2", "2026-01-02T00:00:00Z");
    undated.date_utc = None;
    upsert_message(&tx, "s", "a", &undated, now, now).unwrap();
    assert_eq!(disagreeing(&tx), 0);
    undated.key = ProviderKey::new("m3").unwrap();
    upsert_message(&tx, "s", "a", &undated, now, now).unwrap();
    replace_kind(&tx, "s", "m3", MembershipKind::Mailbox, &inbox).unwrap();
    assert_eq!(disagreeing(&tx), 0);

    // An outbox keyword edit shown at once.
    let edit = StateEdit::keywords(
        ProviderKey::new("m1").unwrap(),
        &BTreeSet::from([Keyword::system(SystemKeyword::Flagged)]),
        &BTreeSet::new(),
    );
    crate::state_edits::queued(&tx, "a", &edit).unwrap();
    assert_eq!(disagreeing(&tx), 0);

    // A tombstone.
    delete_derived_rows(&tx, "s", "m1").unwrap();
    assert_eq!(disagreeing(&tx), 0);
    let left: i64 = tx
        .query_row(
            "SELECT count(*) FROM membership WHERE provider_key = 'm1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(left, 0);
}
