//! The one-mailbox count: its plan, its agreement with the account-wide count, and its cost.

use std::time::{Duration, Instant};

use engine_core::mail::SystemKeyword;
use engine_store::MailboxCounts;

use super::{
    mailbox::{COUNTS_OF_SQL, mailbox_counts, mailbox_counts_of},
    tests::{account, open, plan, seed},
    *,
};

fn id(name: &str) -> MailboxId {
    MailboxId::try_from(name).expect("mailbox")
}

/// The count seeks the mailbox through the partial index and reaches each message by primary
/// key. A scan of `message` would cost the account's size, the very cost the read exists to avoid.
#[test]
fn the_one_mailbox_count_seeks_its_index_and_never_scans_message() {
    let conn = open();
    let plan = plan(
        &conn,
        COUNTS_OF_SQL,
        &[Value::Text("inbox".into()), Value::Text("scope-a".into())],
    );
    assert!(plan.contains("membership_mailbox_date"), "{plan}");
    assert!(!plan.contains("SCAN message"), "{plan}");
    assert!(!plan.contains("SCAN m"), "{plan}");
    assert!(!plan.contains("SCAN d"), "{plan}");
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

/// About 15,000 messages over 62 mailboxes, one of 1,700 and one of 4: the account-wide count
/// walks all of them whichever mailbox the host wants; the one-mailbox count walks the mailbox.
/// Run with `--nocapture` for the numbers. The assertion is only the order of magnitude, with
/// the fastest of several runs on each side so a loaded machine does not decide it.
#[test]
fn the_one_mailbox_count_costs_the_mailboxs_size_not_the_accounts() {
    let mut conn = open();
    let tx = conn.transaction().unwrap();
    let mut n = 0_u32;
    let mut add = |mailbox: &str, count: u32| {
        for _ in 0..count {
            n += 1;
            let flags = i64::from(n.is_multiple_of(3)) * 2;
            seed(
                &tx,
                "scope-a",
                "a",
                &format!("k{n}"),
                None,
                None,
                flags,
                &[mailbox],
            );
        }
    };
    add("big", 1700);
    add("small", 4);
    for folder in 0..60 {
        add(&format!("folder-{folder}"), 220);
    }
    tx.commit().unwrap();
    let a = account("a");
    let fastest = |f: &dyn Fn()| {
        (0..5)
            .map(|_| {
                let start = Instant::now();
                f();
                start.elapsed()
            })
            .min()
            .unwrap_or(Duration::MAX)
    };
    let wide = fastest(&|| {
        mailbox_counts(&conn, &a).unwrap();
    });
    let all = mailbox_counts(&conn, &a).unwrap();
    for name in ["small", "big"] {
        let one = id(name);
        let took = fastest(&|| {
            mailbox_counts_of(&conn, &a, &one).unwrap();
        });
        assert_eq!(mailbox_counts_of(&conn, &a, &one).unwrap(), all[&one]);
        println!(
            "{n} messages: {name} one-mailbox {took:?} vs account-wide {wide:?}",
            n = all.values().map(|c| c.total).sum::<usize>()
        );
        if name == "small" {
            assert!(took * 10 < wide, "{took:?} vs {wide:?}");
        }
    }
}
