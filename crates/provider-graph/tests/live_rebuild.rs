//! Gated live check of the rebuild: a message Exchange cannot convert to MIME answers `$value`
//! with `ErrorMimeContentConversionFailed`, which the plain fetch reports as an unconvertible
//! source (never as an unavailable item), and the rebuild gives a message of its own, with the
//! iCalendar part a meeting message carried and the `Message-ID` it had.
//!
//! Skips unless `GRAPH_ACCESS_TOKEN` and `GRAPH_UNCONVERTIBLE_IDS` (comma-separated message ids
//! `$value` answers that error for) are set. `GRAPH_MAILBOX` reads that mailbox (an application
//! token needs it). `GRAPH_REBUILD_OUT` names a directory the rebuilt sources are written to,
//! one `<n>.eml` each, for importing into a target. Reads only; prints counts, never content.

mod common;

use engine_core::{
    ids::{MailboxId, MessageId},
    mail::Message,
    membership::Memberships,
};
use engine_provider::{LeftOut, Provider};
use provider_graph::{GraphClient, GraphProvider, MailboxPrincipal};

#[tokio::test]
async fn an_unconvertible_message_is_rebuilt_from_its_fields() {
    let (Ok(token), Ok(ids)) = (
        std::env::var("GRAPH_ACCESS_TOKEN"),
        std::env::var("GRAPH_UNCONVERTIBLE_IDS"),
    ) else {
        eprintln!("skipped: GRAPH_ACCESS_TOKEN and GRAPH_UNCONVERTIBLE_IDS are not set");
        return;
    };
    let principal = std::env::var("GRAPH_MAILBOX")
        .ok()
        .filter(|address| !address.is_empty())
        .map_or(MailboxPrincipal::Me, |address| {
            MailboxPrincipal::user(address).expect("an address")
        });
    let client = GraphClient::for_mailbox(
        &token,
        principal,
        &engine_tls::TlsClientConfig::bundled(),
        &engine_http::RetryConfig::default(),
        &engine_http::test_server::user_agent(),
    )
    .expect("client");
    let folder = MailboxId::try_from("archive").unwrap();
    let provider = GraphProvider::new(client, folder.clone());
    let account = common::account();

    let mut rebuilt_count = 0;
    for (n, id) in ids.split(',').enumerate() {
        let message = Message::new(
            MessageId::try_from(id).unwrap(),
            Memberships::of_one(folder.clone()),
        );
        let err = provider
            .fetch_message_source(&account, &message)
            .await
            .expect_err("`$value` fails for this message");
        assert!(err.is_unconvertible_source() && !err.is_item_unavailable());

        let rebuilder = provider.message_rebuilder().expect("Graph rebuilds");
        let rebuilt = rebuilder
            .rebuild_message_source(&account, &message)
            .await
            .expect("a rebuilt source");
        let text = String::from_utf8_lossy(rebuilt.mime().as_bytes());
        assert!(text.contains("Message-ID: <"));
        assert!(text.contains("text/calendar; charset=utf-8; method="));
        assert!(rebuilt.left_out().contains(&LeftOut::TransportHeaders));
        if let Ok(dir) = std::env::var("GRAPH_REBUILD_OUT") {
            std::fs::write(format!("{dir}/{n}.eml"), rebuilt.mime().as_bytes()).expect("write");
        }
        rebuilt_count += 1;
    }
    eprintln!("rebuilt {rebuilt_count} messages");
}
