//! The mailbox counts as they are read: the plan, and the agreement of the two reads.

use engine_core::mail::SystemKeyword;
use engine_store::MailboxCounts;

use super::{
    mailbox::{counts_of_sql, mailbox_counts, mailbox_counts_of},
    tests::{account, open, plan, seed},
    *,
};

fn id(name: &str) -> MailboxId {
    MailboxId::try_from(name).expect("mailbox")
}

/// The count is read from the one row that holds it: no walk of a mailbox's messages.
#[test]
fn the_one_mailbox_count_seeks_its_row() {
    let conn = open();
    let plan = plan(
        &conn,
        &counts_of_sql(true),
        &[Value::Text("a".into()), Value::Text("inbox".into())],
    );
    assert!(
        plan.contains("SEARCH c USING PRIMARY KEY (scope_key=? AND mailbox=?)"),
        "{plan}"
    );
}

#[test]
fn the_one_mailbox_count_matches_the_account_wide_count() {
    let conn = open();
    let seen = i64::from(MailFlags::from_keywords(&[Keyword::system(SystemKeyword::Seen)]).bits());
    seed(
        &conn,
        "scope-a",
        "a",
        "1",
        None,
        None,
        0,
        &["inbox", "work"],
    );
    seed(&conn, "scope-a", "a", "2", None, None, seen, &["inbox"]);
    seed(&conn, "scope-b", "b", "1", None, None, 0, &["inbox"]);
    let all = mailbox_counts(&conn, &account("a"), true).unwrap();
    for (mailbox, counts) in &all {
        assert_eq!(
            &mailbox_counts_of(&conn, &account("a"), mailbox, true).unwrap(),
            counts
        );
    }
    assert_eq!(
        all[&id("inbox")],
        MailboxCounts {
            total: 2,
            unread: 1
        }
    );
    assert_eq!(
        mailbox_counts_of(&conn, &account("a"), &id("empty"), true).unwrap(),
        MailboxCounts::default()
    );

    // Without the stored counts, both reads count the rows and answer the same.
    conn.execute_batch("DELETE FROM mailbox_count").unwrap();
    assert_eq!(mailbox_counts(&conn, &account("a"), false).unwrap(), all);
    for name in ["inbox", "work", "empty"] {
        assert_eq!(
            mailbox_counts_of(&conn, &account("a"), &id(name), false).unwrap(),
            all.get(&id(name)).copied().unwrap_or_default()
        );
    }
}

/// A count below zero, which no write leaves, costs neither the account its other counts nor that
/// mailbox its total.
#[test]
fn a_count_below_zero_reads_as_zero() {
    let conn = open();
    conn.execute_batch(
        "INSERT INTO mailbox_count VALUES
             ('scope-a', 'inbox', 2, 1), ('scope-a', 'work', 3, -1), ('scope-a', 'gone', -1, 0);",
    )
    .unwrap();
    let all = mailbox_counts(&conn, &account("a"), true).unwrap();
    let of = |total, unread| MailboxCounts { total, unread };
    let expected = [(id("inbox"), of(2, 1)), (id("work"), of(3, 0))];
    assert_eq!(all, expected.into());
    for (name, counts) in [("work", of(3, 0)), ("gone", of(0, 0))] {
        let one = mailbox_counts_of(&conn, &account("a"), &id(name), true).unwrap();
        assert_eq!(one, counts);
    }
}
