//! Gated live check of [`GraphClient::list_directory_mailboxes`] against a Microsoft 365 tenant,
//! with an **application** token holding `User.Read.All` and `MailboxSettings.Read`. Read-only.
//!
//! Asserts counts and shapes only, never a name or an address.
//!
//! ```sh
//! GRAPH_APP_ACCESS_TOKEN="$(cargo run -q --manifest-path tools/graph-oauth/Cargo.toml -- app-token)" \
//!   cargo test -p provider-graph --test live_directory -- --nocapture
//! ```

use engine_http::RetryConfig;
use engine_tls::TlsClientConfig;
use provider_graph::{GraphClient, MailboxKind};

#[tokio::test]
async fn a_tenants_mailboxes_are_listed_with_a_kind_each() {
    let Some(token) = std::env::var("GRAPH_APP_ACCESS_TOKEN")
        .ok()
        .filter(|token| !token.is_empty())
    else {
        eprintln!("skipped: GRAPH_APP_ACCESS_TOKEN is not set");
        return;
    };
    let client = GraphClient::connect(
        token,
        &TlsClientConfig::bundled(),
        &RetryConfig::default(),
        &engine_http::test_server::user_agent(),
    )
    .expect("a Graph client");
    let listed = client
        .list_directory_mailboxes()
        .await
        .expect("the tenant lists");
    assert!(!listed.is_empty(), "a tenant has mailboxes");
    let count = |kind| listed.iter().filter(|m| m.kind == kind).count();
    eprintln!(
        "mailboxes {}: user {}, shared {}, room {}, equipment {}, linked {}, others {}, no mailbox {}, unknown {}",
        listed.len(),
        count(MailboxKind::User),
        count(MailboxKind::Shared),
        count(MailboxKind::Room),
        count(MailboxKind::Equipment),
        count(MailboxKind::Linked),
        count(MailboxKind::Others),
        count(MailboxKind::NoMailbox),
        count(MailboxKind::Unknown),
    );
    assert_eq!(
        count(MailboxKind::Unknown),
        0,
        "every purpose is one we name"
    );
}
