//! Gated live proof that a listing at `MessageDetail::Identity` returns the promised fields,
//! the same values `Full` does, from the Gmail API. Read-only: nothing is created or changed.
//! Skips unless `GOOGLE_ACCESS_TOKEN` is set:
//!
//! ```sh
//! GOOGLE_ACCESS_TOKEN="$(cargo run -q --manifest-path tools/google-oauth/Cargo.toml -- token)" \
//!   cargo test -p provider-google --test live_message_detail -- --nocapture
//! ```
//!
//! Lists the account's newest `GMAIL_DETAIL_MAX` messages (default 200) under each detail,
//! compares the promised fields, and prints counts and seconds only.

use std::{collections::BTreeMap, time::Instant};

use engine_core::{ids::AccountId, mail::Message, sync::SyncWindow};
use engine_provider::{MessageDetail, Provider};
use futures_util::StreamExt;
use provider_google::{GmailProvider, GoogleClient};

fn provider(token: &str, detail: MessageDetail) -> GmailProvider {
    let client = GoogleClient::connect(
        token.to_owned(),
        &engine_tls::TlsClientConfig::bundled(),
        &engine_http::RetryConfig::default(),
        &engine_http::test_server::user_agent(),
    )
    .expect("client");
    GmailProvider::new(client).with_message_detail(detail)
}

/// One listing, started again after a minute when Gmail's per-minute quota refuses it; the
/// seconds are those of the attempt that finished.
async fn list(provider: &GmailProvider, max: usize) -> (BTreeMap<String, Message>, f64) {
    for _ in 0..6 {
        if let Some(listed) = try_list(provider, max).await {
            return listed;
        }
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
    }
    panic!("Gmail refused six listings in a row");
}

async fn try_list(
    provider: &GmailProvider,
    max: usize,
) -> Option<(BTreeMap<String, Message>, f64)> {
    let account = AccountId::try_from("live-detail-gmail").unwrap();
    let started = Instant::now();
    let mut stream = provider.stream_email(&account, None, SyncWindow::full().into(), 100, 0);
    let mut messages = BTreeMap::new();
    while messages.len() < max {
        let Some(chunk) = stream.next().await else {
            break;
        };
        let Ok(chunk) = chunk else { return None };
        for message in chunk.changed {
            messages.insert(message.id.key().as_str().to_owned(), message);
        }
    }
    Some((messages, started.elapsed().as_secs_f64()))
}

#[tokio::test]
async fn live_identity_lists_the_promised_fields_as_full_does() {
    let Some(token) = std::env::var("GOOGLE_ACCESS_TOKEN")
        .ok()
        .filter(|t| !t.is_empty())
    else {
        eprintln!("skipping live_message_detail: GOOGLE_ACCESS_TOKEN unset");
        return;
    };
    let max: usize = std::env::var("GMAIL_DETAIL_MAX")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(200);
    let full = provider(&token, MessageDetail::Full);
    let identity = provider(&token, MessageDetail::Identity);
    let (wide, _) = list(&full, max).await;
    let (narrow, _) = list(&identity, max).await;
    assert!(!wide.is_empty(), "the test account holds mail");
    // Each listing stops at a page boundary, so compare what both hold.
    let mut compared = 0;
    for (id, a) in &wide {
        let Some(b) = narrow.get(id) else { continue };
        compared += 1;
        assert_eq!(a.mailboxes, b.mailboxes, "{id}");
        assert_eq!(a.keywords, b.keywords, "{id}");
        assert_eq!(a.received_at, b.received_at, "{id}");
        assert_eq!(a.size, b.size, "{id}");
        assert!(b.received_at.is_some() && b.size.is_some(), "{id}");
        assert_eq!(a.envelope.message_id, b.envelope.message_id, "{id}");
        assert!(
            b.envelope.subject.is_none() && b.envelope.from.is_empty(),
            "{id}"
        );
        assert!(b.envelope.to.is_empty() && b.preview.is_none(), "{id}");
    }
    assert!(compared > 0);
    let with_sender = wide
        .values()
        .filter(|m| !m.envelope.sender.is_empty())
        .count();
    println!(
        "gmail: {with_sender} of {} messages carry a Sender header",
        wide.len()
    );
    for round in 1..=3 {
        let (a, full_secs) = list(&full, max).await;
        let (b, identity_secs) = list(&identity, max).await;
        println!(
            "gmail round {round}: full {} messages {full_secs:.2} s, identity {} messages {identity_secs:.2} s",
            a.len(),
            b.len()
        );
    }
}
