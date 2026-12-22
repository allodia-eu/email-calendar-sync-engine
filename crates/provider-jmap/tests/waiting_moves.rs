//! Where two waiting changes of a message's place leave it, on a server that files a message in
//! several mailboxes at once: as the later one says, not in both destinations.

#[path = "mailboxes_server/mod.rs"]
mod mailboxes_server;

use core::time::Duration;

use engine_core::{
    ids::{AccountId, MailboxId, ProviderKey},
    write::{IdempotencyKey, PendingOp, PendingOpKind, ResourceKey},
};
use engine_provider::{MailEdit, MessageReport, ReportVerdict};
use engine_store::{ManualClock, Store, WorkerId};
use engine_sync::{drain_outbox, queue_mail_edit};
use mailboxes_server::{Server, serve};
use serde_json::json;
use store_sqlite::SqliteStore;

fn message() -> ProviderKey {
    ProviderKey::new("m1").unwrap()
}

fn mailbox(id: &str) -> MailboxId {
    MailboxId::try_from(id).unwrap()
}

fn account() -> AccountId {
    AccountId::try_from("acct").unwrap()
}

fn store() -> SqliteStore<ManualClock> {
    let clock = ManualClock::new("2026-01-02T03:04:05Z".parse().unwrap());
    SqliteStore::open_in_memory(clock).unwrap()
}

/// Drains `store` into `server`; returns where the message is then, and with which keywords.
async fn drained(
    store: &SqliteStore<ManualClock>,
    mut server: Server,
) -> (Vec<String>, Vec<String>) {
    let mut mailboxes = server.mailboxes.as_array().unwrap().clone();
    mailboxes.push(json!({ "id": "junk", "name": "Junk", "role": "junk" }));
    server.mailboxes = mailboxes.into();
    let (server, provider) = serve(server).await;
    let ttl = Duration::from_mins(1);
    drain_outbox(&provider, store, &account(), WorkerId::new("w"), ttl)
        .await
        .unwrap();
    let server = server.lock().unwrap();
    let (filed, keywords) = &server.messages["m1"];
    (
        filed.iter().cloned().collect(),
        keywords.iter().cloned().collect(),
    )
}

/// The other mailboxes the message is in are kept, as one move keeps them.
#[tokio::test]
async fn a_message_moved_twice_while_offline_is_where_it_was_last_moved() {
    for (second, filed) in [
        (
            MailEdit::move_from(message(), mailbox("in"), mailbox("bin")),
            &["bin", "other"][..],
        ),
        (MailEdit::move_to(message(), mailbox("bin")), &["bin"]),
        (
            MailEdit::move_from(message(), mailbox("work"), mailbox("bin")),
            &["bin", "other"],
        ),
    ] {
        let store = store();
        let first = MailEdit::move_from(message(), mailbox("in"), mailbox("work"));
        for (id, edit) in [("first", &first), ("second", &second)] {
            queue_mail_edit(&store, &account(), id, edit).await.unwrap();
        }
        let (left, _) = drained(&store, Server::holding(&[("m1", &["in", "other"])])).await;
        assert_eq!(left, filed, "{second:?}");
    }
}

#[tokio::test]
async fn junk_taken_back_while_offline_leaves_the_message_out_of_junk() {
    let store = store();
    for (id, verdict, destination) in [
        ("junk", ReportVerdict::Junk, "junk"),
        ("not junk", ReportVerdict::NotJunk, "in"),
    ] {
        let report = MessageReport::new(message(), verdict, mailbox(destination));
        let op = PendingOp::new(
            IdempotencyKey::new(id).unwrap(),
            PendingOpKind::MailReport,
            ResourceKey::new("mail:m1").unwrap(),
            serde_json::to_value(report).unwrap(),
        );
        store.enqueue_pending_op(account(), op).await.unwrap();
    }
    // Moved on from where that puts it: both are made, and the message keeps the last verdict.
    let moved = MailEdit::move_from(message(), mailbox("in"), mailbox("work"));
    queue_mail_edit(&store, &account(), "moved", &moved)
        .await
        .unwrap();
    let (filed, keywords) = drained(&store, Server::holding(&[("m1", &["in"])])).await;
    assert_eq!(
        (filed, keywords),
        (vec!["work".to_owned()], vec!["$notjunk".to_owned()])
    );
}
