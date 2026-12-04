//! Gated live check that a listing at `MessageDetail::Identity` returns what it promises, and
//! the same values `Full` does, against the Stalwart harness. Skips with no `STALWART_HTTP_ADDR`.
//!
//! A throwaway mailbox in the scratch account `bob@` holds `MESSAGE_DETAIL_COUNT` messages
//! (default 300); the account's whole mail is listed under each detail, the promised fields are
//! compared message by message, and each listing's wall time is printed (`--nocapture`), counts
//! and seconds only.

use std::{collections::BTreeMap, time::Instant};

use engine_core::{ids::AccountId, mail::Message, sync::SyncWindow};
use engine_provider::{MessageDetail, Provider};
use futures_util::StreamExt;
use provider_jmap::{Credentials, JmapConfig, JmapProvider};
use serde_json::{Value, json};
use stalwart_harness::Harness;

const MAIL: &str = "urn:ietf:params:jmap:mail";
const BATCH: usize = 100;
const ROUNDS: usize = 3;

fn call(harness: &Harness, method: &str, args: &Value) -> Value {
    let body = json!({
        "using": ["urn:ietf:params:jmap:core", MAIL],
        "methodCalls": [[method, args, "0"]],
    });
    let response = harness
        .jmap_post_as(harness.scratch[0].auth(), body.to_string().as_bytes())
        .expect("jmap post");
    let parsed: Value = serde_json::from_str(&response.body_text()).expect("json");
    let answer = &parsed["methodResponses"][0];
    assert_eq!(answer[0], method, "{method} answered {answer}");
    answer[1].clone()
}

/// The throwaway mailbox, destroyed with its messages when the guard drops.
struct Mailbox<'a> {
    harness: &'a Harness,
    account: String,
    id: String,
}

impl Drop for Mailbox<'_> {
    fn drop(&mut self) {
        // No assertion: a second panic during a failed test's unwind would hide the first.
        let _ = self.harness.jmap_post_as(
            self.harness.scratch[0].auth(),
            json!({
                "using": ["urn:ietf:params:jmap:core", MAIL],
                "methodCalls": [["Mailbox/set", {
                    "accountId": self.account,
                    "destroy": [self.id],
                    "onDestroyRemoveEmails": true,
                }, "0"]],
            })
            .to_string()
            .as_bytes(),
        );
    }
}

fn fill<'a>(harness: &'a Harness, name: &str, count: usize) -> Mailbox<'a> {
    let session = harness
        .jmap_session_as(harness.scratch[0].auth())
        .expect("session");
    let account = session["primaryAccounts"][MAIL]
        .as_str()
        .expect("mail account")
        .to_owned();
    let existing = call(
        harness,
        "Mailbox/get",
        &json!({ "accountId": account, "ids": null, "properties": ["name"] }),
    );
    let stale: Vec<Value> = existing["list"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|mailbox| mailbox["name"] == name)
        .map(|mailbox| mailbox["id"].clone())
        .collect();
    if !stale.is_empty() {
        call(
            harness,
            "Mailbox/set",
            &json!({ "accountId": account, "destroy": stale, "onDestroyRemoveEmails": true }),
        );
    }
    let created = call(
        harness,
        "Mailbox/set",
        &json!({ "accountId": account, "create": { "m": { "name": name } } }),
    );
    let id = created["created"]["m"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("mailbox created: {created}"))
        .to_owned();
    let mailbox = Mailbox {
        harness,
        account,
        id,
    };
    for batch in (0..count).collect::<Vec<_>>().chunks(BATCH) {
        let create: serde_json::Map<String, Value> = batch
            .iter()
            .map(|&n| {
                (
                    format!("e{n}"),
                    json!({
                        "mailboxIds": { &mailbox.id: true },
                        "keywords": { "$seen": n % 2 == 0, "$flagged": n % 7 == 0 },
                        "subject": format!("Detail {n}"),
                        "from": [{ "name": "Sender", "email": "sender@example.com" }],
                        "to": [{ "email": "bob@example.com" }, { "email": "carol@example.com" }],
                        "messageId": [format!("detail-{n}@example.com")],
                        "receivedAt": format!("2026-02-01T{:02}:{:02}:00Z", n / 60 % 24, n % 60),
                        "bodyValues": { "b": { "value": "x".repeat(200) } },
                        "textBody": [{ "partId": "b", "type": "text/plain" }],
                    }),
                )
            })
            .collect();
        let result = call(
            harness,
            "Email/set",
            &json!({ "accountId": mailbox.account, "create": create }),
        );
        assert!(
            result["notCreated"].is_null()
                || result["notCreated"]
                    .as_object()
                    .is_some_and(serde_json::Map::is_empty),
            "{}",
            result["notCreated"]
        );
    }
    mailbox
}

async fn connect(harness: &Harness, detail: MessageDetail) -> JmapProvider {
    let auth = harness.scratch[0].auth();
    JmapProvider::connect(JmapConfig::new(
        format!("http://{}", harness.http_addr),
        Credentials::basic(auth.0, auth.1),
        engine_http::test_server::user_agent(),
    ))
    .await
    .expect("connect JMAP")
    .with_message_detail(detail)
}

async fn list(provider: &JmapProvider) -> (BTreeMap<String, Message>, f64) {
    let account = AccountId::try_from("live-detail-jmap").unwrap();
    let started = Instant::now();
    let mut stream = provider.stream_email(&account, None, SyncWindow::full().into(), 500, 0);
    let mut messages = BTreeMap::new();
    while let Some(chunk) = stream.next().await {
        for message in chunk.expect("chunk").changed {
            messages.insert(message.id.key().as_str().to_owned(), message);
        }
    }
    (messages, started.elapsed().as_secs_f64())
}

#[tokio::test]
async fn identity_lists_the_promised_fields_as_full_does() {
    let Some(harness) = Harness::from_env() else {
        eprintln!("skipping: STALWART_HTTP_ADDR unset");
        return;
    };
    harness
        .wait_until_ready(std::time::Duration::from_secs(30))
        .expect("ready");
    let count: usize = std::env::var("MESSAGE_DETAIL_COUNT")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(300);
    let _mailbox = fill(&harness, "Live message detail", count);

    let full = connect(&harness, MessageDetail::Full).await;
    let identity = connect(&harness, MessageDetail::Identity).await;
    let (wide, _) = list(&full).await;
    let (narrow, _) = list(&identity).await;
    assert!(wide.len() >= count, "{} listed", wide.len());
    assert_eq!(
        wide.keys().collect::<Vec<_>>(),
        narrow.keys().collect::<Vec<_>>()
    );
    for (id, a) in &wide {
        let b = &narrow[id];
        assert_eq!(a.mailboxes, b.mailboxes, "{id}");
        assert_eq!(a.keywords, b.keywords, "{id}");
        assert_eq!(a.received_at, b.received_at, "{id}");
        assert_eq!(a.size, b.size, "{id}");
        assert_eq!(a.blob_id, b.blob_id, "{id}");
        assert!(b.blob_id.is_some(), "{id}: the blob stays");
        assert_eq!(a.envelope.message_id, b.envelope.message_id, "{id}");
        // What Identity does not promise is not asked for.
        assert!(
            b.envelope.subject.is_none() && b.envelope.from.is_empty(),
            "{id}"
        );
        assert!(b.envelope.to.is_empty() && b.preview.is_none(), "{id}");
    }
    let planted = wide
        .values()
        .filter(|m| !m.envelope.message_id.is_empty())
        .count();
    assert!(planted >= count);

    for round in 1..=ROUNDS {
        let (_, full_secs) = list(&full).await;
        let (_, identity_secs) = list(&identity).await;
        println!(
            "jmap round {round}: {} messages, full {full_secs:.2} s, identity {identity_secs:.2} s",
            wide.len()
        );
    }
}
