//! Gated live proof: what Google's refusals read as through `ProviderError::cause`, by status and
//! code only. Read-only: it signs in with a token that is not one. Skips unless
//! `GOOGLE_ACCESS_TOKEN` is set (see `live_provider.rs`).

use engine_core::ids::AccountId;
use engine_provider::{Provider, ProviderError};
use provider_google::{GmailProvider, GoogleClient};

fn provider(token: String) -> GmailProvider {
    let client = GoogleClient::connect(
        token,
        &engine_tls::TlsClientConfig::bundled(),
        &engine_http::RetryConfig::default(),
        &engine_http::test_server::user_agent(),
    )
    .expect("client");
    GmailProvider::new(client)
}

fn said(what: &str, error: &ProviderError) -> String {
    let cause = error.cause().map(ToString::to_string).unwrap_or_default();
    println!("google: {what}: class {:?}, cause [{cause}]", error.class());
    cause
}

#[tokio::test]
async fn live_google_refusals_read_as_their_status_and_reason() {
    let Some(_real) = std::env::var("GOOGLE_ACCESS_TOKEN")
        .ok()
        .filter(|t| !t.is_empty())
    else {
        eprintln!("skipping live_failure_cause: GOOGLE_ACCESS_TOKEN unset");
        return;
    };
    let account = AccountId::try_from("failure-cause-live").unwrap();

    // A token that is not one.
    let error = provider("not-a-token".to_owned())
        .sync_email(&account, None)
        .await
        .expect_err("no such token");
    let cause = said("a token that is not one", &error);
    assert!(cause.starts_with("HTTP 401"), "{cause}");
}
