//! Gated live proof: what a Stalwart refusal reads as through [`ProviderError::cause`], by status
//! and code only. Skips with no `STALWART_HTTP_ADDR`.
//!
//! Each refusal is provoked with a request that asks for it, and what is asserted is the status
//! and the code the adapter reads off the answer.
//!
//! ```sh
//! STALWART_HTTP_ADDR=127.0.0.1:18080 \
//!   cargo test -p provider-jmap --test live_failure_cause -- --nocapture
//! ```

use engine_core::ids::MailboxId;
use engine_provider::{MailboxEdit, MailboxWrites, ProviderError};
use provider_jmap::{
    Credentials, JmapAccountId, JmapClient, JmapConfig, JmapProvider, Request, capability,
};
use serde_json::json;
use stalwart_harness::Harness;

mod common;

fn harness() -> Option<Harness> {
    let harness = Harness::from_env();
    if harness.is_none() {
        eprintln!("skipping live_failure_cause: STALWART_HTTP_ADDR unset");
    }
    harness
}

fn said(label: &str, error: impl Into<ProviderError>) -> String {
    let error: ProviderError = error.into();
    let cause = error.cause().map(ToString::to_string).unwrap_or_default();
    println!("{label}: class {:?}, cause [{cause}]", error.class());
    cause
}

#[tokio::test]
async fn live_a_method_error_a_set_error_and_a_request_refusal_read_as_their_status_and_code() {
    let Some(harness) = harness() else { return };
    let config = || {
        JmapConfig::new(
            format!("http://{}", harness.http_addr),
            Credentials::basic(&harness.account, &harness.password),
            engine_http::test_server::user_agent(),
        )
    };
    let client = JmapClient::connect(config()).await.expect("connect");

    // A method error: an account the session does not list.
    let mut request = Request::new([capability::CORE, capability::MAIL]);
    let refused = request.invoke(
        "Mailbox/get",
        json!({ "accountId": JmapAccountId::new("no-such-account") }),
    );
    let response = client.execute(&request).await.expect("execute");
    let method = response.result(&refused).expect_err("a method error");
    assert_eq!(said("method error", method), "HTTP 200 accountNotFound");

    // A request-level refusal: a capability the server does not have.
    let mut request = Request::new(["urn:example:not-a-capability"]);
    request.invoke("Core/echo", json!({}));
    let unknown = client.execute(&request).await.expect_err("a 400");
    assert_eq!(
        said("unknown capability", unknown),
        "HTTP 400 unknownCapability"
    );

    // Bad credentials are refused before any session exists.
    let Err(wrong) = JmapClient::connect(JmapConfig::new(
        format!("http://{}", harness.http_addr),
        Credentials::basic(&harness.account, "not-the-password"),
        engine_http::test_server::user_agent(),
    ))
    .await
    else {
        panic!("a 401");
    };
    let cause = said("wrong password", wrong);
    assert!(cause.starts_with("HTTP 401"), "{cause}");

    // A set error through the provider: a folder that is not there.
    let provider: JmapProvider = common::connect(&harness).await;
    let gone = MailboxEdit::Update {
        target: MailboxId::try_from("zzzzzz").unwrap(),
        name: "x".to_owned(),
        parent: None,
    };
    let error = provider
        .edit_mailbox(&common::account(), &gone)
        .await
        .expect_err("a missing folder");
    let cause = said("rename of a missing folder", error);
    assert!(cause.starts_with("HTTP 200 "), "{cause}");
}
