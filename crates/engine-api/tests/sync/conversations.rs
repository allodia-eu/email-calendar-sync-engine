//! A threaded folder list through the facade, and the queued edits it hides rows for.

use std::sync::{Arc, Mutex};

use engine_api::{
    ChangedMessages, Engine, MailConversation, MailPlace, QueuedRemoval, ThreadId, ThreadRef,
};

use super::*;

fn on_thread(id: &str, mailbox: &str, thread: &str, received: &str) -> Message {
    let mut message = message(id, mailbox, "subject");
    message.received_at = Some(received.parse().unwrap());
    let thread = ThreadId::try_from(thread).unwrap();
    message.thread = Some(ThreadRef::provider_assigned(thread));
    message
}

fn places(conversations: &[MailConversation]) -> Vec<&str> {
    let keys = conversations.iter().map(|found| found.place.key.as_str());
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
    let inbox = [(account(), MailboxId::try_from("a").unwrap())];

    let first = engine.conversation_page(&inbox, None, 1).await.unwrap();
    assert_eq!(places(&first.conversations), ["long-2"]);
    assert_eq!(first.conversations[0].members.len(), 2);
    assert!(first.more);
    let after: &MailPlace = &first.conversations[0].place;
    let next = engine.conversation_page(&inbox, Some(after), 1).await;
    let next = next.unwrap();
    assert_eq!(places(&next.conversations), ["asked"]);
    assert!(!next.more);

    let asked = ["reply", "never-stored"].map(|key| ProviderKey::new(key).unwrap());
    let changes = engine.conversations_of(&inbox, &account(), &asked).await;
    let changes = changes.unwrap();
    assert_eq!(changes.current, next.conversations);
    assert_eq!(changes.gone, asked[1..]);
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
    let engine = Engine::open(&db).unwrap();
    let moved = engine.queue_mail_edit(&account(), "move", &archive).await;
    let deleted = engine.queue_mail_edit(&account(), "delete", &delete).await;
    let (moved, deleted) = (moved.unwrap(), deleted.unwrap());
    drop(engine);

    let engine = Engine::open(&db).unwrap();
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
