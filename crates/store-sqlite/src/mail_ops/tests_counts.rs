//! The one-mailbox count: its plan, its agreement with the account-wide count, and its unread rule.

use engine_core::mail::SystemKeyword;
use engine_store::MailboxCounts;

use super::{
    mailbox::{
        TOTAL_OF_SQL, TOTALS_SQL, mailbox_counts, mailbox_counts_of, unread_of_sql, unread_sql,
    },
    tests::{account, open, plan, seed},
    *,
};

fn id(name: &str) -> MailboxId {
    MailboxId::try_from(name).expect("mailbox")
}

/// Each step of a counting read is a search of a covering index, so no page of `message`, whose
/// rows are wide, is read, and the unread half walks the unread alone.
#[test]
fn the_counting_reads_touch_indexes_only() {
    let conn = open();
    let one = [Value::Text("scope-a".into()), Value::Text("inbox".into())];
    let (unread, lookup) = ("message_unread", "membership_lookup");
    for (sql, params, indexes) in [
        (TOTAL_OF_SQL.to_owned(), &one[..], &[lookup][..]),
        (unread_of_sql(), &one[..], &[unread, lookup][..]),
        (TOTALS_SQL.to_owned(), &one[..1], &[lookup][..]),
    ] {
        let plan = plan(&conn, &sql, params);
        let steps: Vec<&str> = plan.split(" | ").collect();
        assert_eq!(steps.len(), indexes.len(), "{plan}");
        for (step, index) in steps.iter().zip(indexes) {
            assert!(step.starts_with("SEARCH "), "{plan}");
            assert!(
                step.contains(&format!("USING COVERING INDEX {index} ")),
                "{plan}"
            );
        }
    }
    // The mailboxes of an unread message are a range of the memberships' own key.
    let plan = plan(&conn, &unread_sql(), &one[..1]);
    assert!(
        plan.starts_with("SEARCH m USING COVERING INDEX message_unread (scope_key=?) | SEARCH b "),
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

/// The unread rule in SQL is [`MailFlags::is_unread`] for every set of flags, and for a bit this
/// build has no name for.
#[test]
fn the_unread_count_follows_is_unread_for_every_set_of_flags() {
    let conn = open();
    let named = 0..=[
        SystemKeyword::Seen,
        SystemKeyword::Flagged,
        SystemKeyword::Draft,
        SystemKeyword::Answered,
    ]
    .into_iter()
    .map(|k| MailFlags::from_keywords(&[Keyword::system(k)]).bits())
    .sum::<u32>();
    assert_eq!(named, 0..=15, "every combination is tried");
    for bits in named.flat_map(|bits| [bits, bits | 1 << 31]) {
        let (key, stored) = (bits.to_string(), i64::from(bits));
        seed(&conn, "scope-a", "a", &key, None, None, stored, &[&key]);
        let counts = MailboxCounts {
            total: 1,
            unread: usize::from(MailFlags::from_bits(bits).is_unread()),
        };
        let one = mailbox_counts_of(&conn, &account("a"), &id(&key)).unwrap();
        assert_eq!(one, counts, "{bits:#b}");
        let all = mailbox_counts(&conn, &account("a")).unwrap();
        assert_eq!(all[&id(&key)], counts, "{bits:#b}");
    }
}

/// A count takes several statements, and a sync may commit between two of them. A message moving
/// between two scopes of the account is still counted once, never twice or not at all.
#[test]
fn a_commit_between_two_statements_does_not_reach_a_count() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("counts.db");
    let mut writer = Connection::open(&path).unwrap();
    writer.pragma_update(None, "journal_mode", "WAL").unwrap();
    crate::migrations::migrate(&mut writer).unwrap();
    writer
        .execute_batch(
            "INSERT INTO sync_scope (scope_key, account, token) VALUES ('s1', 'a', 1), ('s2', 'a', 1)",
        )
        .unwrap();
    seed(&writer, "s1", "a", "k", None, None, 0, &["inbox"]);
    let reader = Connection::open(&path).unwrap();
    let moving = std::thread::spawn(move || {
        for turn in 0..2_000 {
            let to = if turn % 2 == 0 { "s2" } else { "s1" };
            writer
                .execute_batch(&format!(
                    "BEGIN; UPDATE message SET scope_key = '{to}';
                     UPDATE membership SET scope_key = '{to}'; COMMIT;"
                ))
                .unwrap();
        }
    });
    let held = MailboxCounts {
        total: 1,
        unread: 1,
    };
    while !moving.is_finished() {
        let one = mailbox_counts_of(&reader, &account("a"), &id("inbox")).unwrap();
        assert_eq!(one, held);
        let all = mailbox_counts(&reader, &account("a")).unwrap();
        assert_eq!(all.get(&id("inbox")), Some(&held));
    }
    moving.join().unwrap();
}
