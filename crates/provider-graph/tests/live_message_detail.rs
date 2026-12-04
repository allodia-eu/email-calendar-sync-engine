//! Gated live check that a [`MessageDetail::Identity`] listing reads what it promises, and
//! nothing a person wrote: the first pages of the inbox, listed at both details, agree on every
//! promised field, and the identity listing carries no subject, addresses or preview. Prints the
//! seconds each page took (no content). A cursor an identity listing ended at is followed at
//! identity, and starts a full listing over as a snapshot.
//!
//! Skips unless `GRAPH_ACCESS_TOKEN` is set; see `live_provider.rs` for how to mint one. With
//! `GRAPH_MAILBOX` set it reads that mailbox (`/users/{address}`, as an application token
//! needs), else the signed-in user's. Reads only.

mod common;

use std::{collections::BTreeMap, time::Instant};

use engine_core::{
    ids::MailboxId,
    mail::Message,
    sync::{MailboxWindows, SyncState},
};
use engine_provider::{MessageDetail, PassMode, Provider};
use futures_util::StreamExt;
use provider_graph::{GraphClient, GraphProvider, MailboxPrincipal};

const PAGES: usize = 3;

fn inbox(token: &str, detail: MessageDetail) -> GraphProvider {
    let principal = std::env::var("GRAPH_MAILBOX")
        .ok()
        .filter(|address| !address.is_empty())
        .map_or(MailboxPrincipal::Me, |address| {
            MailboxPrincipal::user(address).expect("an address")
        });
    let client = GraphClient::for_mailbox(
        token,
        principal,
        &engine_tls::TlsClientConfig::bundled(),
        &engine_http::RetryConfig::default(),
        &engine_http::test_server::user_agent(),
    )
    .expect("client");
    GraphProvider::new(client, MailboxId::try_from("inbox").unwrap()).with_message_detail(detail)
}

/// The first [`PAGES`] pages of a snapshot, by provider key.
async fn first_pages(of: &GraphProvider, label: &str) -> BTreeMap<String, Message> {
    let account = common::account();
    // `chunk_size` 0: each chunk that carries messages is one server page.
    let mut stream = of.stream_email(&account, None, MailboxWindows::default(), 0, 0);
    let mut messages = BTreeMap::new();
    let mut pages = 0;
    let mut started = Instant::now();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.expect("a page");
        if chunk.changed.is_empty() {
            continue;
        }
        eprintln!(
            "{label}: page {pages}, {} messages, {:.2} s",
            chunk.changed.len(),
            started.elapsed().as_secs_f64()
        );
        for message in chunk.changed {
            messages.insert(message.id.key().as_str().to_owned(), message);
        }
        pages += 1;
        if pages == PAGES {
            break;
        }
        started = Instant::now();
    }
    messages
}

/// What [`MessageDetail::Identity`] promises.
fn promised(message: &Message) -> impl PartialEq + std::fmt::Debug + '_ {
    (
        &message.envelope.message_id,
        message.received_at,
        message.size,
        &message.keywords,
        message.mailboxes.iter().collect::<Vec<_>>(),
    )
}

#[tokio::test]
async fn live_an_identity_listing_reads_what_it_promises_and_no_more() {
    let Some(token) = common::token() else {
        eprintln!(
            "skipping live_an_identity_listing_reads_what_it_promises: GRAPH_ACCESS_TOKEN unset"
        );
        return;
    };
    let full = first_pages(&inbox(&token, MessageDetail::Full), "full").await;
    let identity = first_pages(&inbox(&token, MessageDetail::Identity), "identity").await;

    let mut compared = 0;
    for (key, narrow) in &identity {
        let envelope = &narrow.envelope;
        assert!(
            envelope.subject.is_none()
                && envelope.from.is_empty()
                && envelope.sender.is_empty()
                && envelope.to.is_empty()
                && envelope.cc.is_empty()
                && narrow.preview.is_none(),
            "an identity listing read content"
        );
        // A snapshot's pages need not come in the same order twice: compare what both read.
        if let Some(whole) = full.get(key) {
            assert_eq!(
                promised(narrow),
                promised(whole),
                "a promised field differs"
            );
            compared += 1;
        }
    }
    eprintln!(
        "compared {compared} of {} identity and {} full messages",
        identity.len(),
        full.len()
    );
    assert!(compared > 0, "the two listings shared no message");
}

/// Lists the inbox from `cursor` to its end: the pass's mode, whether any message carried a
/// subject, and the cursor it ended at.
async fn to_the_end(of: &GraphProvider, cursor: Option<&SyncState>) -> (PassMode, bool, SyncState) {
    let account = common::account();
    let mut stream = of.stream_email(&account, cursor, MailboxWindows::default(), 0, 0);
    let (mut mode, mut subjects, mut last) = (None, false, None);
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.expect("a page");
        mode.get_or_insert(chunk.mode);
        subjects |= chunk.changed.iter().any(|m| m.envelope.subject.is_some());
        last = chunk.advance_to.or(last);
    }
    (mode.expect("a chunk"), subjects, last.expect("a cursor"))
}

#[tokio::test]
async fn live_a_cursor_is_followed_only_at_its_own_detail() {
    let Some(token) = common::token() else {
        eprintln!(
            "skipping live_a_cursor_is_followed_only_at_its_own_detail: GRAPH_ACCESS_TOKEN unset"
        );
        return;
    };
    let (_, subjects, cursor) = to_the_end(&inbox(&token, MessageDetail::Identity), None).await;
    assert!(!subjects, "an identity listing read a subject");

    // At its own detail the cursor is followed: Graph accepts the link without its mark.
    let (mode, ..) = to_the_end(&inbox(&token, MessageDetail::Identity), Some(&cursor)).await;
    assert_eq!(mode, PassMode::Additive, "a delta");

    // At full detail it would go on reading identity only, so the listing starts over.
    let (mode, subjects, _) = to_the_end(&inbox(&token, MessageDetail::Full), Some(&cursor)).await;
    assert_eq!(mode, PassMode::Reconcile, "a snapshot");
    assert!(subjects, "a full listing read no subject");
}
