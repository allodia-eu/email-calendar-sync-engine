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
        &counts_of_sql(),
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
    let all = mailbox_counts(&conn, &account("a")).unwrap();
    for (mailbox, counts) in &all {
        assert_eq!(
            &mailbox_counts_of(&conn, &account("a"), mailbox).unwrap(),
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
        mailbox_counts_of(&conn, &account("a"), &id("empty")).unwrap(),
        MailboxCounts::default()
    );
}
