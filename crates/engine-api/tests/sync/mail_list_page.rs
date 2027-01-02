//! A folder's list through the facade in either grouping, and the queued edits it hides rows for.

use std::sync::{Arc, Mutex};

use engine_api::{
    ChangedMessages, Engine, MailListEntry, MailListGrouping, MailPlace, QueuedRemoval, ThreadId,
    ThreadRef,
};

use super::*;

fn on_thread(id: &str, mailbox: &str, thread: &str, received: &str) -> Message {
    let mut message = message(id, mailbox, "subject");
    message.received_at = Some(received.parse().unwrap());
    let thread = ThreadId::try_from(thread).unwrap();
    message.thread = Some(ThreadRef::provider_assigned(thread));
    message
}

fn places(entries: &[MailListEntry]) -> Vec<&str> {
    let keys = entries.iter().map(|entry| entry.place.key.as_str());
    keys.collect()
}

#[tokio::test]
async fn a_threaded_list_is_read_a_page_at_a_time_and_by_changed_message() {
    let engine = Engine::open_in_memory().unwrap();
    let provider = FakeProvider {
        mailboxes: vec![
            mailbox("a", "Inbox", Some(MailboxRole::Inbox)),
            mailbox("s", "Sent", Some(MailboxRole::Sent)),
        ],
        messages: vec![
            on_thread("long-1", "a", "long", "2026-04-01T00:00:00Z"),
            on_thread("long-2", "a", "long", "2026-04-02T00:00:00Z"),
            on_thread("asked", "a", "answered", "2026-03-01T00:00:00Z"),
            on_thread("reply", "s", "answered", "2026-05-01T00:00:00Z"),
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
    let (of, inbox) = (account(), [(account(), MailboxId::try_from("a").unwrap())]);

    let first = engine
        .mail_list_page(&inbox, MailListGrouping::Conversations, None, 1)
        .await
        .unwrap();
    assert_eq!(places(&first.entries), ["long-2"]);
    assert_eq!(first.entries[0].members.len(), 2);
    assert!(first.more);
    let after: &MailPlace = &first.entries[0].place;
    let next = engine
        .mail_list_page(&inbox, MailListGrouping::Conversations, Some(after), 1)
        .await;
    let next = next.unwrap();
    assert_eq!(places(&next.entries), ["asked"]);
    assert!(!next.more);

    let asked = ["reply", "never-stored"].map(|key| ProviderKey::new(key).unwrap());
    let changes = engine
        .mail_list_changes(&inbox, MailListGrouping::Conversations, &of, &asked)
        .await;
    let changes = changes.unwrap();
    assert_eq!(changes.current, next.entries);
    assert_eq!(changes.gone, asked[1..]);

    let messages = MailListGrouping::Messages;
    let flat = engine.mail_list_page(&inbox, messages, None, 2).await;
    let flat = flat.unwrap();
    assert_eq!(places(&flat.entries), ["long-2", "long-1"]);
    assert!(flat.more);
    let changes = engine.mail_list_changes(&inbox, messages, &of, &asked);
    assert_eq!(changes.await.unwrap().gone, asked);
}

/// The watcher names a message as its move is queued and as the server refuses it, and the list
/// asked about it leaves it out and shows it again.
#[tokio::test]
async fn a_queued_move_leaves_the_list_and_a_refused_one_is_back() {
    let engine = Engine::open_in_memory().unwrap();
    let provider = SubmittingProvider {
        inner: FakeProvider {
            mailboxes: vec![mailbox("a", "Inbox", Some(MailboxRole::Inbox))],
            messages: vec![
                on_thread("m1", "a", "talk", "2026-04-01T00:00:00Z"),
                on_thread("m2", "a", "talk", "2026-04-02T00:00:00Z"),
            ],
            ..FakeProvider::new()
        },
        fail: true,
        unfiled: false,
    };
    let providers = core::slice::from_ref(&provider);
    let synced = engine
        .sync_mail(providers, &account(), plain(), &quiet())
        .await;
    assert!(synced.is_ok());
    let told = Arc::new(Mutex::new(Vec::new()));
    let heard = Arc::clone(&told);
    engine.watch_mail(move |change| heard.lock().unwrap().push(change.messages.clone()));
    let (of, inbox) = (account(), [(account(), MailboxId::try_from("a").unwrap())]);
    let newest = ProviderKey::new("m2").unwrap();
    let archive = MailEdit::MoveTo {
        target: newest.clone(),
        destination: MailboxId::try_from("archive").unwrap(),
        source: Some(inbox[0].1.clone()),
    };
    let named = ChangedMessages::Keys(vec![newest.clone()]);
    let asked = core::slice::from_ref(&newest);

    let op = engine.queue_mail_edit(&account(), "move", &archive).await;
    assert!(told.lock().unwrap().drain(..).any(|keys| keys == named));
    for grouping in [MailListGrouping::Messages, MailListGrouping::Conversations] {
        let page = engine.mail_list_page(&inbox, grouping, None, 5).await;
        assert_eq!(places(&page.unwrap().entries), ["m1"]);
        let changes = engine.mail_list_changes(&inbox, grouping, &of, asked);
        assert_eq!(changes.await.unwrap().gone, asked);
    }

    let sent = engine
        .send_mail_edit(&provider, &account(), op.unwrap(), &archive)
        .await;
    assert!(sent.is_err(), "{sent:?}");
    assert!(told.lock().unwrap().drain(..).any(|keys| keys == named));
    for grouping in [MailListGrouping::Messages, MailListGrouping::Conversations] {
        let changes = engine.mail_list_changes(&inbox, grouping, &of, asked);
        let changes = changes.await.unwrap();
        assert_eq!(places(&changes.current), ["m2"]);
        assert_eq!(changes.gone, []);
    }
}

#[tokio::test]
async fn queued_removals_outlast_a_restart_and_the_answer_until_a_sync() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("engine.sqlite");
    let id = |name: &str| MailboxId::try_from(name).unwrap();
    let archive = MailEdit::MoveTo {
        target: ProviderKey::new("m1").unwrap(),
        destination: id("archive"),
        source: Some(id("a")),
    };
    let delete = MailEdit::Delete {
        target: ProviderKey::new("m2").unwrap(),
    };
    let engine = Engine::open(&db, None).unwrap();
    let moved = engine.queue_mail_edit(&account(), "move", &archive).await;
    let deleted = engine.queue_mail_edit(&account(), "delete", &delete).await;
    let (moved, deleted) = (moved.unwrap(), deleted.unwrap());
    drop(engine);

    let engine = Engine::open(&db, None).unwrap();
    let of_the_move = QueuedRemoval {
        op: moved,
        message: archive.target().clone(),
        source: Some(id("a")),
        destination: Some(id("archive")),
    };
    let of_the_delete = QueuedRemoval {
        op: deleted,
        message: delete.target().clone(),
        source: None,
        destination: None,
    };
    let listed = engine.queued_removals(&account()).await.unwrap();
    let both = [of_the_move, of_the_delete.clone()];
    assert_eq!(listed, both);

    let provider = SubmittingProvider {
        inner: FakeProvider::new(),
        fail: false,
        unfiled: false,
    };
    engine
        .send_mail_edit(&provider, &account(), moved, &archive)
        .await
        .unwrap();
    assert_eq!(engine.queued_removals(&account()).await.unwrap(), both);

    let told = Arc::new(Mutex::new(Vec::new()));
    let heard = Arc::clone(&told);
    engine.watch_mail(move |change| heard.lock().unwrap().push(change.clone()));
    let providers = core::slice::from_ref(&provider);
    let synced = engine
        .sync_mail(providers, &account(), plain(), &quiet())
        .await;
    assert!(synced.is_ok(), "{synced:?}");
    let left = engine.queued_removals(&account()).await.unwrap();
    assert_eq!(left, [of_the_delete]);
    let named = told.lock().unwrap().iter().any(|change| {
        let ChangedMessages::Keys(keys) = &change.messages else {
            return false;
        };
        change.account == account() && keys.contains(archive.target())
    });
    assert!(named, "the message is told as its removal leaves the list");
}
