//! Per-mailbox message and unread counts through the facade, read from the index.

use engine_api::{Engine, MailboxCounts};

use super::*;

fn with_keywords(mut message: Message, keywords: &[SystemKeyword]) -> Message {
    for keyword in keywords {
        message.keywords.insert(Keyword::system(*keyword));
    }
    message
}

fn counts(total: usize, unread: usize) -> MailboxCounts {
    MailboxCounts { total, unread }
}

#[tokio::test]
async fn a_folder_list_reads_its_badges_without_loading_messages() {
    let engine = Engine::open_in_memory().unwrap();
    let provider = FakeProvider {
        mailboxes: vec![
            mailbox("a", "Inbox", Some(MailboxRole::Inbox)),
            mailbox("d", "Drafts", Some(MailboxRole::Drafts)),
            mailbox("e", "Empty", None),
        ],
        messages: vec![
            message("new", "a", "unread"),
            with_keywords(message("old", "a", "read"), &[SystemKeyword::Seen]),
            with_keywords(message("wip", "d", "draft"), &[SystemKeyword::Draft]),
        ],
        ..FakeProvider::new()
    };
    engine
        .sync_mail(
            core::slice::from_ref(&provider),
            &account(),
            plain(),
            &quiet(),
        )
        .await;

    let counts_now = engine.mailbox_counts(&account()).await.unwrap();
    let id = |name: &str| MailboxId::try_from(name).unwrap();
    assert_eq!(counts_now.get(&id("a")), Some(&counts(2, 1)));
    assert_eq!(
        counts_now.get(&id("d")),
        Some(&counts(1, 0)),
        "a draft is never unread"
    );
    assert_eq!(
        counts_now.get(&id("e")),
        None,
        "an empty mailbox has no entry"
    );
    assert_eq!(counts_now.len(), 2);
    assert_eq!(engine.recount_mailboxes().await.unwrap(), 0);

    // Another account's mail is not counted, and an unknown account has nothing.
    let other = AccountId::try_from("acct-other").unwrap();
    assert!(engine.mailbox_counts(&other).await.unwrap().is_empty());
}

#[tokio::test]
async fn one_folders_badge_is_read_alone_and_agrees_with_the_folder_list() {
    let engine = Engine::open_in_memory().unwrap();
    let provider = FakeProvider {
        mailboxes: vec![
            mailbox("a", "Inbox", Some(MailboxRole::Inbox)),
            mailbox("e", "Empty", None),
        ],
        messages: vec![
            message("new", "a", "unread"),
            with_keywords(message("old", "a", "read"), &[SystemKeyword::Seen]),
        ],
        ..FakeProvider::new()
    };
    engine
        .sync_mail(
            core::slice::from_ref(&provider),
            &account(),
            plain(),
            &quiet(),
        )
        .await;
    let id = |name: &str| MailboxId::try_from(name).unwrap();
    assert_eq!(
        engine
            .mailbox_counts_of(&account(), &id("a"))
            .await
            .unwrap(),
        counts(2, 1)
    );
    assert_eq!(
        engine
            .mailbox_counts_of(&account(), &id("e"))
            .await
            .unwrap(),
        counts(0, 0),
        "an empty mailbox is zero, not absent"
    );
    let other = AccountId::try_from("acct-other").unwrap();
    assert_eq!(
        engine.mailbox_counts_of(&other, &id("a")).await.unwrap(),
        counts(0, 0)
    );
}
