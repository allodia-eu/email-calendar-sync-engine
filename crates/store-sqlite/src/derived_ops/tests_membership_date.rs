//! `membership.date_utc` is a copy of `message.date_utc` the triggers of v24 keep; whatever path
//! writes either table, the two agree. No path leaves a membership without its message either,
//! which is what lets a mailbox be counted from its memberships alone.

use std::collections::BTreeSet;

use engine_core::{
    ids::{MailboxId, MessageId, ProviderKey},
    mail::{Importance, Keyword, MailFlags, Message, SystemKeyword},
    membership::Memberships,
    search_index::{MailRow, MailStateRow, MembershipKind, project_message},
    version::RevisionTokens,
    write::StateEdit,
};
use engine_store::DerivedWrite;
use rusqlite::Connection;

use super::{
    apply_derived, delete_derived_rows,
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

/// Mailbox memberships whose message is not stored.
fn unfiled(conn: &Connection) -> i64 {
    conn.query_row(
        "SELECT count(*) FROM membership b WHERE kind = 'mailbox' AND NOT EXISTS (
             SELECT 1 FROM message m
              WHERE m.scope_key = b.scope_key AND m.provider_key = b.provider_key)",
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

/// Every path that writes a mailbox membership has its message in the same transaction, and the
/// two leave together. No foreign key says so: a change to a message the store does not hold must
/// write nothing.
#[test]
fn no_write_path_leaves_a_mailbox_membership_without_its_message() {
    let mut conn = open();
    let tx = conn.transaction().unwrap();
    let now = "2026-04-01T00:00:00Z".parse().unwrap();
    let count = |tx: &Connection| -> i64 {
        tx.query_row(
            "SELECT count(*) FROM membership WHERE kind = 'mailbox'",
            [],
            |row| row.get(0),
        )
        .unwrap()
    };
    let mut message = Message::new(
        MessageId::try_from("m1").unwrap(),
        Memberships::of_one(MailboxId::try_from("inbox").unwrap()),
    );
    let mut derived = DerivedWrite::empty();
    derived.push_mail(project_message(&message));
    message.id = MessageId::try_from("m2").unwrap();
    derived.push_mail(project_message(&message));
    apply_derived(&tx, "s", &derived, now).unwrap();
    assert_eq!((count(&tx), unfiled(&tx)), (2, 0), "a sync's page");

    let to_work = |key: &str| MailStateRow {
        key: ProviderKey::new(key).unwrap(),
        flags: MailFlags::default(),
        keywords: Vec::new(),
        mailboxes: Some(vec!["work".to_owned()]),
        categories: None,
        revisions: RevisionTokens::default(),
        last_modified: None,
    };
    for key in ["m1", "not-held"] {
        apply_state_change(&tx, "s", &to_work(key)).unwrap();
        assert_eq!((count(&tx), unfiled(&tx)), (2, 0), "{key} moved");
        let edit = StateEdit {
            key: ProviderKey::new(key).unwrap(),
            kind: MembershipKind::Mailbox,
            add: BTreeSet::from(["later".to_owned()]),
            remove: BTreeSet::from(["work".to_owned()]),
        };
        crate::state_edits::queued(&tx, "a", &edit).unwrap();
        assert_eq!((count(&tx), unfiled(&tx)), (2, 0), "{key} edited");
    }
    let mut removed = DerivedWrite::empty();
    removed.removed.push(ProviderKey::new("m2").unwrap());
    apply_derived(&tx, "s", &removed, now).unwrap();
    assert_eq!((count(&tx), unfiled(&tx)), (1, 0), "derived rows removed");
    crate::scope_ops::tombstone(&tx, "s", "m1").unwrap();
    assert_eq!((count(&tx), unfiled(&tx)), (0, 0), "a tombstone");
}
