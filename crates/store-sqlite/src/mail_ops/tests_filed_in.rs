//! The newest-mail-in-chosen-mailboxes read: its plan, its rows, and the date its index relies on.

use engine_core::{
    mail::{Importance, MailFlags},
    search_index::{MailRow, MembershipKind},
    version::RevisionTokens,
};

use super::{
    mailbox::{DATED_SQL, UNDATED_SQL, newest_filed_in, one_row_sql},
    tests::{account, keys, open, plan, seed},
    *,
};
use crate::derived_ops::mail::{replace_kind, upsert_message};

fn id(name: &str) -> MailboxId {
    MailboxId::try_from(name).expect("mailbox")
}

/// Each walk is a range of the partial index read backwards: no sort, and no more of the mailbox
/// visited than the page. The message is reached by its primary key.
#[test]
fn the_filed_in_read_walks_ranges_of_its_index_without_a_sort() {
    let conn = open();
    let text = |value: &str| Value::Text(value.to_owned());
    let folder = [text("inbox"), text("scope-a"), Value::Integer(100)];
    let bound = [text("2026-03-01T00:00:00.000000000Z"), text("k")];
    let dated = [&folder[..], &bound[..]].concat();
    let undated = [&folder[..], &bound[1..]].concat();
    for (sql, params, range) in [
        (DATED_SQL, dated, "(date_utc,provider_key)<(?,?)"),
        (UNDATED_SQL, undated, "date_utc=? AND provider_key<?"),
    ] {
        let sought = format!(
            "SEARCH d USING COVERING INDEX membership_mailbox_date (value=? AND scope_key=? AND \
             {range})"
        );
        assert_eq!(plan(&conn, sql, &params), sought);
    }
    let plan = plan(&conn, &one_row_sql(), &[text("scope-a"), text("k")]);
    assert!(
        plan.contains("SEARCH m") && !plan.contains("SCAN"),
        "{plan}"
    );
}

/// Undated mail, which no apply leaves behind and a stored row may still be, ends the list, across
/// accounts as within one.
#[test]
fn pages_reach_the_undated_mail_at_the_end() {
    let conn = open();
    for (acct, key, date) in [
        ("a", "a-dated", Some("2026-03-01T00:00:00.000000000Z")),
        ("a", "a-u1", None),
        ("a", "a-u2", None),
        ("b", "b-u1", None),
        ("b", "b-u2", None),
    ] {
        let scope = format!("scope-{acct}");
        seed(&conn, &scope, acct, key, date, None, 0, &["inbox"]);
    }
    let accounts = [account("a"), account("b")];
    let pairs = accounts.clone().map(|account| (account, id("inbox")));
    let list = ["a-dated", "b-u2", "b-u1", "a-u2", "a-u1"];
    for limit in 1..=5 {
        let (mut read, mut place) = (Vec::new(), None);
        while read.len() < list.len() {
            let page = newest_filed_in(&conn, &accounts, &pairs, place.as_ref(), limit).unwrap();
            place = Some(page.last().expect("a next page").place());
            read.extend(keys(&page));
        }
        assert_eq!(read, list, "{limit} a page");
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
        keys(&newest_filed_in(&conn, &accounts, pairs, None, limit).unwrap())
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
    let only_a = newest_filed_in(&conn, &[account("a")], &both[2..], None, 100).unwrap();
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
