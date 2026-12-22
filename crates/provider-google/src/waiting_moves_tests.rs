//! Where two waiting changes of a message's place leave it: under the label it was last moved to,
//! not under both, through the real transport and the outbox's drain.

use core::time::Duration;
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
};

use engine_core::ids::{AccountId, MailboxId, ProviderKey};
use engine_http::test_server::{answering, reply};
use engine_provider::MailEdit;
use engine_store::{ManualClock, WorkerId};
use engine_sync::{drain_outbox, queue_mail_edit};
use serde_json::{Value, json};
use store_sqlite::SqliteStore;

use crate::{
    GmailProvider, GoogleClient,
    test_support::{retry, tls, user_agent},
};

fn names(ids: &[&str]) -> BTreeSet<String> {
    ids.iter().map(|id| (*id).to_owned()).collect()
}

/// The labels the message has once `edits`, queued in that order, are drained: a server that
/// changes them as `messages.modify` asks.
async fn labels_after(edits: &[MailEdit]) -> BTreeSet<String> {
    let labels = Arc::new(Mutex::new(names(&["INBOX", "UNREAD", "L9"])));
    let on_server = Arc::clone(&labels);
    let (base, _) = answering(move |request| {
        let (head, body) = request.split_once("\r\n\r\n").unwrap();
        let mut labels = on_server.lock().unwrap();
        if head.starts_with("POST") {
            assert!(head.contains("/messages/m1/modify"), "{head}");
            let body: Value = serde_json::from_str(body).unwrap();
            for id in body["removeLabelIds"].as_array().into_iter().flatten() {
                labels.remove(id.as_str().unwrap());
            }
            for id in body["addLabelIds"].as_array().into_iter().flatten() {
                labels.insert(id.as_str().unwrap().to_owned());
            }
        }
        let answer = if head.contains("/users/me/labels") {
            json!({ "labels": [] })
        } else {
            json!({ "id": "m1", "labelIds": *labels })
        };
        reply("200 OK", "application/json", &answer.to_string())
    });
    let client = GoogleClient::with_base("token", base, tls(), &retry(), &user_agent()).unwrap();
    let account = AccountId::try_from("acct").unwrap();
    let clock = ManualClock::new("2026-01-02T03:04:05Z".parse().unwrap());
    let store = SqliteStore::open_in_memory(clock).unwrap();
    for (n, edit) in edits.iter().enumerate() {
        queue_mail_edit(&store, &account, &n.to_string(), edit)
            .await
            .unwrap();
    }
    let provider = GmailProvider::new(client);
    let ttl = Duration::from_mins(5);
    drain_outbox(&provider, &store, &account, WorkerId::new("w"), ttl)
        .await
        .unwrap();
    labels.lock().unwrap().clone()
}

#[tokio::test]
async fn a_message_moved_twice_while_offline_is_where_it_was_last_moved() {
    let message = || ProviderKey::new("m1").unwrap();
    let mailbox = |id: &str| MailboxId::try_from(id).unwrap();
    let first = MailEdit::move_from(message(), mailbox("INBOX"), mailbox("L1"));
    for (second, expected) in [
        (
            MailEdit::move_from(message(), mailbox("INBOX"), mailbox("L2")),
            &["L2", "L9", "UNREAD"][..],
        ),
        (
            MailEdit::move_to(message(), mailbox("L2")),
            &["L2", "UNREAD"],
        ),
        (
            MailEdit::move_from(message(), mailbox("L1"), mailbox("L2")),
            &["L2", "L9", "UNREAD"],
        ),
    ] {
        let left = labels_after(&[first.clone(), second.clone()]).await;
        assert_eq!(left, names(expected), "{second:?}");
    }
}
