//! A message whose answer cannot be read: the feed names it and goes on, and `stream_email`, which
//! has no way to name it, fails as it would pass over the message for good.

use std::sync::Arc;

use engine_core::{
    ids::ProviderKey,
    mail::Message,
    sync::{MailboxWindows, SyncState, SyncWindow},
};
use engine_provider::{Account, Checkpoint, Collected, FeedChanges, FeedTuning, Provider};
use serde_json::{Value, json};

use super::JmapAccount;
use crate::{
    JmapProvider,
    provider::{
        bounded_server::{BoundedServer, email},
        provider_test_support::account,
    },
};

/// Message `n`, filed in no mailbox (RFC 8621 §4.1.1 forbids it).
fn filed_nowhere(n: usize) -> Value {
    let mut email = email(n);
    email["mailboxIds"] = json!({});
    email
}

/// Message `n` with a keyword and a date outside their grammar.
fn odd(n: usize) -> Value {
    let mut email = email(n);
    email["keywords"] = json!({ "$flagged": true, "not a keyword": true });
    email["receivedAt"] = json!("2026-07-05 10:00");
    email
}

fn jmap(server: &Arc<BoundedServer>) -> JmapAccount {
    let provider = JmapProvider::with_executor(Box::new(server.clone()));
    JmapAccount::new(provider, account())
}

fn key(n: usize) -> ProviderKey {
    ProviderKey::new(email(n)["id"].as_str().unwrap()).unwrap()
}

fn keys(messages: &[Message]) -> Vec<ProviderKey> {
    messages.iter().map(|m| m.id.key().clone()).collect()
}

/// A finished pass from `state`, two messages a page.
async fn changes(jmap: &JmapAccount, state: Option<&str>) -> FeedChanges {
    let from = state.map(|state| Checkpoint::new(jmap.scope(), SyncState::new(state)));
    let tuning = FeedTuning {
        fetch_batch: 2,
        chunk_size: 1,
    };
    let window = MailboxWindows::new(SyncWindow::full());
    let (feed, scope) = (jmap.mail_feed().unwrap(), jmap.scope());
    match Collected::read(feed, &scope, from.as_ref(), window, tuning).await {
        Ok(Collected::Finished(finished)) => finished.changes().clone(),
        other => panic!("the pass reached its end: {other:?}"),
    }
}

/// It stays in the present set: the server has it, and nothing is deleted for it.
#[tokio::test]
async fn a_snapshot_names_what_it_cannot_read_and_lists_the_rest() {
    let server = Arc::new(BoundedServer::new(500));
    server.seed(
        "Email",
        [
            email(0),
            filed_nowhere(1),
            odd(2),
            email(3),
            filed_nowhere(4),
        ],
    );
    let read = changes(&jmap(&server), None).await;
    assert_eq!(keys(&read.changed), [key(0), key(2), key(3)]);
    assert_eq!(read.unreadable, [key(1), key(4)]);
    assert_eq!(read.present, [0, 1, 2, 3, 4].map(key));
    let odd = &read.changed[1];
    assert!(odd.received_at.is_none());
    assert_eq!(odd.keywords.len(), 1);
}

#[tokio::test]
async fn a_delta_names_an_arrival_and_a_change_it_cannot_read() {
    let server = Arc::new(BoundedServer::new(500));
    server.seed("Email", (0..3).map(email));
    let from = server.state("Email");
    server.change("Email", |store| {
        store.upsert(filed_nowhere(1));
        store.upsert(odd(2));
        store.upsert(email(3));
        store.upsert(filed_nowhere(4));
    });
    let read = changes(&jmap(&server), Some(&from)).await;
    assert_eq!(keys(&read.changed), [key(3)]);
    assert_eq!(read.patched.len(), 1);
    assert_eq!(read.patched[0].state.keywords.len(), 1);
    assert_eq!(read.unreadable, [key(1), key(4)]);
}

/// A store behind `stream_email` has no place to keep "this one is missing", and the cursor would
/// pass it: a listing and a delta that hold one both fail. An odd property fails neither.
#[tokio::test]
async fn the_provider_fails_on_a_message_it_cannot_name() {
    let server = Arc::new(BoundedServer::new(500));
    server.seed("Email", [email(0), odd(1)]);
    let provider = JmapProvider::with_executor(Box::new(server.clone()));
    let first = provider.sync_email(&account(), None).await;
    let cursor = first.expect("an odd property").next_cursor;
    server.change("Email", |store| store.upsert(odd(0)));
    let delta = provider.sync_email(&account(), Some(&cursor)).await;
    let cursor = delta.expect("an odd property").next_cursor;
    server.change("Email", |store| store.upsert(filed_nowhere(2)));
    for from in [Some(&cursor), None] {
        assert!(provider.sync_email(&account(), from).await.is_err());
    }
}
