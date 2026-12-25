//! Gated live integration: a mailbox's list, paged and ordered by the server.
//!
//! The offline suite answers from canned pages, so it cannot show that the server takes
//! `collapseThreads`, a `Thread/get` by back-reference to the rows and the property lists asked
//! for. The order expected here is written by hand, not read from the server.
//!
//! ```sh
//! STALWART_HTTP_ADDR=127.0.0.1:18080 \
//!   cargo test -p provider-jmap --all-features --test live_account_queries -- --nocapture
//! ```

use engine_core::{
    ids::ProviderKey,
    mail::{MailboxRole, Message},
};
use engine_provider::{Account, ListFrom, MailList};

#[allow(
    dead_code,
    reason = "shared with the suites on the feed and guarded writes"
)]
mod own_mailbox;
use own_mailbox::OwnMailbox;

const TOP: ListFrom = ListFrom::Position(0);

fn subjects(messages: &[Message]) -> Vec<&str> {
    let subject = |m: &'_ Message| m.envelope.subject.is_some();
    assert!(messages.iter().all(subject), "a row has its subject");
    messages
        .iter()
        .filter_map(|m| m.envelope.subject.as_deref())
        .collect()
}

fn keys(messages: &[Message]) -> Vec<ProviderKey> {
    messages.iter().map(|m| m.id.key().clone()).collect()
}

#[tokio::test]
async fn pages_of_a_mailbox_join_into_its_list_newest_first() {
    let Some(own) = OwnMailbox::new("listflat") else {
        return;
    };
    // Filed in another order than they list in, two of them a second apart.
    for (subject, received) in [
        ("d", "2026-03-04T10:00:00Z"),
        ("a", "2026-03-07T09:00:00Z"),
        ("g", "2025-12-31T23:59:59Z"),
        ("c", "2026-03-04T10:00:01Z"),
        ("f", "2026-02-28T12:00:00Z"),
        ("b", "2026-03-06T23:59:59Z"),
        ("e", "2026-03-01T00:00:00Z"),
    ] {
        own.plant("Filed", subject, received);
    }
    own.plant("inbox", "elsewhere", "2026-03-05T00:00:00Z");
    let jmap = own.jmap().await;
    let queries = jmap.mail_queries().unwrap();
    let list = MailList::messages(own.mailbox("Filed"));
    let mut state = None;
    for (position, rows) in [
        (0, vec!["a", "b", "c"]),
        (3, vec!["d", "e", "f"]),
        (6, vec!["g"]),
        (9, vec![]),
    ] {
        let from = ListFrom::Position(position);
        let page = queries.page(&list, &from, 3).await.unwrap();
        assert_eq!(subjects(&page.messages), rows);
        assert_eq!(page.total, Some(7));
        assert_eq!(page.threads, []);
        if !rows.is_empty() {
            assert_eq!(page.position, position);
        }
        assert!(page.state.is_some());
        assert_eq!(*state.get_or_insert(page.state.clone()), page.state);
        let row = page.messages.first();
        assert!(row.is_none_or(|row| row.received_at.is_some() && row.thread_id().is_some()));
    }
}

#[tokio::test]
async fn a_conversation_is_one_row_with_its_messages_from_every_mailbox() {
    let Some(own) = OwnMailbox::new("listthreads") else {
        return;
    };
    let day = |day: u8| format!("2026-05-0{day}T08:00:00Z");
    let first = own.plant_reply("inbox", "topic", &day(1), "t1", None);
    let sent = own.plant_reply("sent", "Re: topic", &day(2), "t2", Some("t1"));
    let single = own.plant_reply("inbox", "single", &day(3), "s1", None);
    let newest = own.plant_reply("inbox", "Re: topic", &day(4), "t3", Some("t2"));
    let jmap = own.jmap().await;
    let queries = jmap.mail_queries().unwrap();
    let inbox = own.mailbox("inbox");
    let list = MailList::conversations(inbox.clone());
    let page = queries.page(&list, &TOP, 10).await.unwrap();

    assert_eq!(keys(&page.messages), [newest.clone(), single.clone()]);
    assert_eq!(page.total, Some(2));
    let read: Vec<(usize, Vec<ProviderKey>)> = page
        .threads
        .iter()
        .map(|thread| (thread.size, keys(&thread.members)))
        .collect();
    assert_eq!(read, [(3, vec![first, sent, newest]), (1, vec![single])]);
    let role = |id| {
        let folder = page.folders.iter().find(|folder| folder.id == id);
        folder.and_then(|folder| folder.role.clone())
    };
    assert_eq!(role(inbox), Some(MailboxRole::Inbox));
    let reply = &page.threads[0].members[1];
    let filed = reply.mailboxes.iter().next().unwrap().clone();
    assert_eq!(role(filed), Some(MailboxRole::Sent));

    // Without collapsing, the same mailbox has a row per message.
    let list = MailList::messages(own.mailbox("inbox"));
    let page = queries.page(&list, &TOP, 10).await.unwrap();
    assert_eq!(page.total, Some(3));
}

/// The server names mailboxes and messages from the start of each account, so two accounts share
/// ids: a list reads its own account's all the same.
#[tokio::test]
async fn two_accounts_that_share_ids_each_list_their_own_mail() {
    let (Some(one), Some(two)) = (OwnMailbox::new("listone"), OwnMailbox::new("listtwo")) else {
        return;
    };
    let mut planted = Vec::new();
    for (own, subject) in [(&one, "of one"), (&two, "of two")] {
        planted.push(own.plant("inbox", subject, "2026-03-04T10:00:00Z"));
    }
    assert_eq!(planted[0], planted[1], "both accounts name it the same");
    assert_eq!(one.mailbox("inbox"), two.mailbox("inbox"));
    let (first, second) = (one.jmap().await, two.jmap().await);
    let list = MailList::conversations(one.mailbox("inbox"));
    let of_one = first.mail_queries().unwrap().page(&list, &TOP, 10);
    let of_two = second.mail_queries().unwrap().page(&list, &TOP, 10);
    let (of_one, of_two) = tokio::join!(of_one, of_two);
    for (page, subject) in [(of_one.unwrap(), "of one"), (of_two.unwrap(), "of two")] {
        assert_eq!(subjects(&page.messages), [subject]);
        assert_eq!(subjects(&page.threads[0].members), [subject]);
    }
}
