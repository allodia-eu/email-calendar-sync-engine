//! `MessageDetail` on the listing: the `properties` of every `Email/get` it sends, and that the
//! promised fields still come out of an object carrying only those properties.

use std::sync::Arc;

use engine_core::sync::{SyncState, SyncWindow, Widening};
use engine_provider::{MessageDetail, Provider};
use futures_util::StreamExt;
use serde_json::json;

use crate::{
    JmapProvider,
    mail::{EMAIL_PROPERTIES, message_from_json},
    provider::{
        bounded_server::{BoundedServer, email},
        provider_test_support::account,
    },
};

fn gets(server: &BoundedServer) -> Vec<Vec<String>> {
    server
        .requests
        .lock()
        .unwrap()
        .iter()
        .flat_map(|request| request["methodCalls"].as_array().unwrap().clone())
        // The one ahead of a walk reads the state and names no message.
        .filter(|call| call[0] == "Email/get" && call[1]["ids"] != json!([]))
        .map(|call| {
            call[1]["properties"]
                .as_array()
                .expect("properties are named")
                .iter()
                .map(|p| p.as_str().unwrap().to_owned())
                .collect()
        })
        .collect()
}

async fn list(detail: Option<MessageDetail>) -> Vec<Vec<String>> {
    let server = Arc::new(BoundedServer::new(50));
    server.seed("Email", (0..3).map(email));
    let mut provider = JmapProvider::with_executor(Box::new(server.clone()));
    if let Some(detail) = detail {
        provider = provider.with_message_detail(detail);
    }
    let account = account();
    let stream = provider.stream_email(&account, None, SyncWindow::full().into(), 10, 0);
    stream
        .for_each(|chunk| async { drop(chunk.unwrap()) })
        .await;
    gets(&server)
}

#[tokio::test]
async fn identity_asks_for_the_identity_properties_only() {
    let sent = list(Some(MessageDetail::Identity)).await;
    assert_ne!(sent.len(), 0, "no Email/get was sent");
    for properties in sent {
        let mut properties = properties;
        properties.sort();
        assert_eq!(
            properties,
            [
                "blobId",
                "id",
                "keywords",
                "mailboxIds",
                "messageId",
                "receivedAt",
                "size"
            ]
        );
    }
}

#[tokio::test]
async fn full_and_the_default_ask_for_everything_as_before() {
    for detail in [None, Some(MessageDetail::Full)] {
        for properties in list(detail).await {
            assert_eq!(properties, EMAIL_PROPERTIES);
        }
    }
}

#[tokio::test]
async fn a_widening_band_honours_the_detail_too() {
    let server = Arc::new(BoundedServer::new(50));
    server.seed("Email", (0..3).map(email));
    let provider = JmapProvider::with_executor(Box::new(server.clone()))
        .with_message_detail(MessageDetail::Identity);
    let since =
        |month| SyncWindow::since(engine_core::time::CalendarDate::new(2026, month, 1).unwrap());
    let widening = Widening::new(since(4).into(), since(1).into()).unwrap();
    let cursor = SyncState::new("0");
    provider
        .widen_email(&account(), &cursor, &widening, 10, 0)
        .for_each(|chunk| async { drop(chunk.unwrap()) })
        .await;
    let sent = gets(&server);
    assert_ne!(sent.len(), 0, "no Email/get was sent");
    assert!(sent.iter().all(|properties| properties.len() == 7));
}

#[test]
fn the_promised_fields_come_out_of_an_identity_object() {
    let message = message_from_json(&json!({
        "id": "m1",
        "blobId": "b1",
        "mailboxIds": { "inbox": true },
        "keywords": { "$seen": true },
        "size": 4096,
        "receivedAt": "2026-01-05T10:00:00Z",
        "messageId": ["a@example.com"]
    }))
    .unwrap();
    assert_eq!(message.blob_id.unwrap().as_str(), "b1");
    assert_eq!(message.size, Some(4096));
    assert_eq!(message.keywords.len(), 1);
    assert_eq!(message.envelope.message_id.len(), 1);
    assert!(message.received_at.is_some());
}
