//! The newest-mail-in-chosen-mailboxes read: its plan, its rows, and the date its index relies on.

use engine_core::{
    mail::{Importance, MailFlags},
    search_index::{MailRow, MembershipKind},
    version::RevisionTokens,
};

use super::{
    mailbox::{WALK_SQL, newest_filed_in, one_row_sql},
    tests::{account, keys, open, plan, seed},
    *,
};
use crate::derived_ops::mail::{replace_kind, upsert_message};

fn id(name: &str) -> MailboxId {
    MailboxId::try_from(name).expect("mailbox")
}

/// The walk is the partial index read backwards: no sort, no scan of the membership table, and the
/// message is reached by its primary key. A plan that sorted would read the whole folder to return
/// one page of it, with the same rows.
#[test]
fn the_filed_in_read_walks_its_index_without_a_sort() {
    let conn = open();
    for sql in [WALK_SQL.to_owned(), one_row_sql()] {
        let params = if sql == WALK_SQL {
            vec![
                Value::Text("inbox".into()),
                Value::Text("scope-a".into()),
                Value::Integer(100),
            ]
        } else {
            vec![Value::Text("scope-a".into()), Value::Text("k".into())]
        };
        let plan = plan(&conn, &sql, &params);
        assert!(!plan.contains("TEMP B-TREE"), "{plan}");
        assert!(!plan.contains("SCAN"), "{plan}");
        if sql == WALK_SQL {
            assert!(
                plan.contains("COVERING INDEX membership_mailbox_date"),
                "{plan}"
            );
        }
    }
}

#[test]
fn it_reads_each_mailbox_within_its_own_account_and_keeps_a_message_once() {
    let conn = open();
    let rows = [
        ("scope-a", "a", "a1", "2026-03-01T00:00:00Z", &["inbox"][..]),
        (
            "scope-a",
            "a",
            "a2",
            "2026-02-01T00:00:00Z",
            &["inbox", "work"],
        ),
        ("scope-a", "a", "a3", "2026-01-01T00:00:00Z", &["work"]),
        ("scope-b", "b", "b1", "2026-02-15T00:00:00Z", &["inbox"]),
    ];
    for (scope, acct, key, date, mailboxes) in rows {
        seed(&conn, scope, acct, key, Some(date), None, 0, mailboxes);
    }
    seed(
        &conn,
        "scope-a",
        "a",
        "a-undated",
        None,
        None,
        0,
        &["inbox"],
    );
    let accounts = [account("a"), account("b")];
    let read = |pairs: &[(AccountId, MailboxId)], limit| {
        keys(&newest_filed_in(&conn, &accounts, pairs, limit).unwrap())
    };

    let both = [
        (account("a"), id("inbox")),
        (account("a"), id("work")),
        (account("b"), id("inbox")),
    ];
    assert_eq!(
        read(&both, 100),
        vec!["a1", "b1", "a2", "a3", "a-undated"],
        "one ordered window, a2 once, undated last"
    );
    assert_eq!(read(&both, 2), vec!["a1", "b1"]);
    assert_eq!(
        read(&[(account("b"), id("work"))], 100),
        Vec::<String>::new()
    );
    assert_eq!(
        read(&[(account("a"), id("inbox"))], 100),
        vec!["a1", "a2", "a-undated"],
        "b's inbox is not a's"
    );
    let only_a = newest_filed_in(&conn, &[account("a")], &both[2..], 100).unwrap();
    assert!(only_a.is_empty(), "a pair outside the accounts asked about");
}

fn mail_row(key: &str, date: &str) -> MailRow {
    MailRow {
        key: ProviderKey::new(key).unwrap(),
        thread_id: None,
        message_id: None,
        date_utc: Some(at(date)),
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

fn at(text: &str) -> UtcDateTime {
    text.parse().expect("instant")
}

fn stored_date(conn: &Connection, key: &str) -> Option<String> {
    conn.query_row(
        "SELECT date_utc FROM membership WHERE provider_key = ?1 AND kind = 'mailbox'",
        [key],
        |row| row.get(0),
    )
    .unwrap()
}

/// The date on a membership row follows the message's, whichever of the two is written first, and
/// a later upsert that moves the date moves it.
#[test]
fn a_memberships_date_follows_its_message_in_either_write_order() {
    let mut conn = open();
    let tx = conn.transaction().unwrap();
    let mailbox = [String::from("inbox")];

    upsert_message(
        &tx,
        "scope-a",
        "a",
        &mail_row("m-first", "2026-01-01T00:00:00Z"),
        at("2026-04-01T00:00:00Z"),
        at("2026-04-01T00:00:00Z"),
    )
    .unwrap();
    replace_kind(&tx, "scope-a", "m-first", MembershipKind::Mailbox, &mailbox).unwrap();
    replace_kind(&tx, "scope-a", "m-late", MembershipKind::Mailbox, &mailbox).unwrap();
    upsert_message(
        &tx,
        "scope-a",
        "a",
        &mail_row("m-late", "2026-02-01T00:00:00Z"),
        at("2026-04-01T00:00:00Z"),
        at("2026-04-01T00:00:00Z"),
    )
    .unwrap();
    assert_eq!(
        stored_date(&tx, "m-first").as_deref(),
        Some("2026-01-01T00:00:00.000000000Z")
    );
    assert_eq!(
        stored_date(&tx, "m-late").as_deref(),
        Some("2026-02-01T00:00:00.000000000Z")
    );

    upsert_message(
        &tx,
        "scope-a",
        "a",
        &mail_row("m-first", "2026-03-01T00:00:00Z"),
        at("2026-04-01T00:00:00Z"),
        at("2026-04-01T00:00:00Z"),
    )
    .unwrap();
    assert_eq!(
        stored_date(&tx, "m-first").as_deref(),
        Some("2026-03-01T00:00:00.000000000Z"),
        "an upsert that moves the date moves its memberships'"
    );
}
