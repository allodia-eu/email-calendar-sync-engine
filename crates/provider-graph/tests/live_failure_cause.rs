//! Gated live proof: what Microsoft Graph's refusals read as through `ProviderError::cause`, by
//! status and code only. Read-only: it lists a folder that is not there, and signs in with a
//! token that is not one. Skips unless `GRAPH_ACCESS_TOKEN` is set (see `live_provider.rs`).

use engine_core::ids::{AccountId, MailboxId};
use engine_provider::{Provider, ProviderError};
use provider_graph::{GraphClient, GraphProvider};

fn provider(token: String, folder: &str) -> GraphProvider {
    let client = GraphClient::connect(
        token,
        &engine_tls::TlsClientConfig::bundled(),
        &engine_http::RetryConfig::default(),
        &engine_http::test_server::user_agent(),
    )
    .expect("client");
    GraphProvider::new(client, MailboxId::try_from(folder).unwrap())
}

fn said(what: &str, error: &ProviderError) -> String {
    let cause = error.cause().map(ToString::to_string).unwrap_or_default();
    println!("graph: {what}: class {:?}, cause [{cause}]", error.class());
    cause
}

#[tokio::test]
async fn live_graph_refusals_read_as_their_status_and_code() {
    let Some(token) = std::env::var("GRAPH_ACCESS_TOKEN")
        .ok()
        .filter(|t| !t.is_empty())
    else {
        eprintln!("skipping live_failure_cause: GRAPH_ACCESS_TOKEN unset");
        return;
    };
    let account = AccountId::try_from("failure-cause-live").unwrap();

    // A folder id nobody has.
    let missing = provider(
        token,
        "AAMkAGMadeUpFolderId0000000000000000000000000000000000AAA=",
    );
    let error = missing
        .sync_email(&account, None)
        .await
        .expect_err("no such folder");
    let cause = said("a made-up folder id", &error);
    assert!(
        cause.starts_with("HTTP 400") || cause.starts_with("HTTP 404"),
        "{cause}"
    );
    assert!(cause.split(' ').count() >= 3, "a code was named: {cause}");

    // A token that is not one.
    let wrong = provider("not-a-token".to_owned(), "inbox");
    let error = wrong
        .sync_email(&account, None)
        .await
        .expect_err("no such token");
    let cause = said("a token that is not one", &error);
    assert!(cause.starts_with("HTTP 401"), "{cause}");
}
