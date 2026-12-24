//! Gated live: one `JmapEndpoint` serves two accounts of the Stalwart harness. Each bind
//! signs in as its own subject and reads its own session, a subject's second connect makes no
//! session request, and an account addressed with another's credential is refused.
//!
//! The offline suite (`src/endpoint_tests.rs`) asserts what each request carried against a fake
//! that answers by `Authorization`; only a server says that two real sessions differ and that
//! the credential, not the account id, is what it checks. Each claim has its control: the
//! sessions' account ids differ, the session fetches are counted through the connect observer
//! (the control: the first connect of each subject does count one), and the cross-account call
//! is the one that fails.
//!
//! ```sh
//! STALWART_HTTP_ADDR=127.0.0.1:18080 \
//!   cargo test -p provider-jmap --test live_endpoint -- --nocapture
//! ```

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use engine_core::ids::SharedAccountId;
use engine_provider::{
    ConnectObserver, ConnectStep, Credential, CredentialSource, CredentialSubject, FixedCredential,
};
use provider_jmap::{
    JmapClient, JmapEndpoint, JmapEndpointConfig, JmapError, Request, SessionDocument, capability,
};
use serde_json::json;
use stalwart_harness::Harness;

/// Counts the session resources the server served.
#[derive(Default)]
struct Fetches(AtomicUsize);

impl ConnectObserver for Fetches {
    fn step(&self, step: &ConnectStep<'_>) {
        if matches!(step, ConnectStep::Authenticated) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
}

fn source(subject: &str, address: &str, password: &str) -> Arc<dyn CredentialSource> {
    Arc::new(FixedCredential::new(
        CredentialSubject::new(subject),
        Credential::password(address, password),
    ))
}

async fn mailboxes(client: &JmapClient, account: &str) -> Result<usize, JmapError> {
    let mut request = Request::new([capability::CORE, capability::MAIL]);
    let call = request.invoke("Mailbox/get", json!({ "accountId": account, "ids": null }));
    let response = client.execute(&request).await?;
    Ok(response.result(&call)?["list"]
        .as_array()
        .map_or(0, Vec::len))
}

#[tokio::test]
async fn live_two_accounts_on_one_endpoint_keep_their_own_sessions_and_credentials() {
    let Some(harness) = Harness::from_env() else {
        eprintln!("skipping live_endpoint: STALWART_HTTP_ADDR unset");
        return;
    };
    harness
        .wait_until_ready(std::time::Duration::from_secs(30))
        .expect("harness ready");
    let fetches = Arc::new(Fetches::default());
    let endpoint = JmapEndpoint::new(
        JmapEndpointConfig::new(
            format!("http://{}", harness.http_addr),
            engine_http::test_server::user_agent(),
        )
        .with_connect_observer(Arc::clone(&fetches) as Arc<dyn ConnectObserver>),
    )
    .expect("an endpoint");
    let (bob, carol) = (&harness.scratch[0], &harness.scratch[1]);
    let bob_source = source("live-endpoint-bob", &bob.address, &bob.password);
    let carol_source = source("live-endpoint-carol", &carol.address, &carol.password);

    let first = endpoint
        .bind(Arc::clone(&bob_source))
        .connect()
        .await
        .expect("bob connects");
    assert_eq!(
        fetches.0.load(Ordering::SeqCst),
        1,
        "bob's session was fetched"
    );
    let carols = endpoint
        .bind(Arc::clone(&carol_source))
        .connect()
        .await
        .expect("carol connects");
    assert_eq!(fetches.0.load(Ordering::SeqCst), 2, "and carol's, her own");
    let again = endpoint
        .bind(bob_source)
        .connect()
        .await
        .expect("bob connects again");
    assert_eq!(
        fetches.0.load(Ordering::SeqCst),
        2,
        "bob's second connect asked the server for nothing"
    );

    let bobs_account = again
        .session()
        .mail_account_id()
        .expect("bob's mail account");
    let carols_account = carols
        .session()
        .mail_account_id()
        .expect("carol's mail account");
    assert!(bobs_account != carols_account, "two sessions, two accounts");
    assert!(
        first.session().mail_account_id().expect("account") == bobs_account,
        "the cached session is not bob's"
    );

    // Each reads its own mailboxes through the cached session, with its own credential.
    assert!(
        mailboxes(&again, bobs_account.as_str())
            .await
            .expect("bob's own")
            > 0
    );
    assert!(
        mailboxes(&carols, carols_account.as_str())
            .await
            .expect("carol's own")
            > 0
    );
    // The control: the credential decides, not the account id. Carol cannot read bob's.
    let crossed = mailboxes(&carols, bobs_account.as_str()).await;
    assert!(
        crossed.is_err(),
        "carol read bob's mailboxes with her own credential: {crossed:?}"
    );
}

/// A session the host read is taken for the endpoint's own: no session request, and the calls over
/// it are answered. The control is the count, which the test above shows to move on a read.
/// An account the server does not list is then asked for once, and is no such account.
#[tokio::test]
async fn live_a_session_the_host_read_is_not_read_again() {
    let Some(harness) = Harness::from_env() else {
        eprintln!("skipping live_endpoint: STALWART_HTTP_ADDR unset");
        return;
    };
    harness
        .wait_until_ready(std::time::Duration::from_secs(30))
        .expect("harness ready");
    let base = format!("http://{}", harness.http_addr);
    let fetches = Arc::new(Fetches::default());
    let config = JmapEndpointConfig::new(&base, engine_http::test_server::user_agent())
        .with_connect_observer(Arc::clone(&fetches) as Arc<dyn ConnectObserver>);
    let endpoint = JmapEndpoint::new(config).expect("an endpoint");
    let bob = &harness.scratch[0];
    let read = harness
        .jmap_session_as((&bob.address, &bob.password))
        .expect("the host's own read");
    let held = SessionDocument::new(read, &format!("{base}/jmap/session")).expect("a document");
    let bob_source = source("live-endpoint-held", &bob.address, &bob.password);

    let binding = endpoint.bind(Arc::clone(&bob_source));
    let client = binding.with_session(Arc::new(held)).connect().await;
    let client = client.expect("bob connects");
    let account = client.session().mail_account_id().expect("bob's account");
    assert!(mailboxes(&client, account.as_str()).await.expect("bob's") > 0);
    assert_eq!(fetches.0.load(Ordering::SeqCst), 0);

    let gone = SharedAccountId::try_from("no-such-account").expect("an id");
    let binding = endpoint.bind(bob_source).with_shared_account(gone);
    let answer = binding.connect().await;
    assert!(
        matches!(answer, Err(JmapError::NoSuchAccount)),
        "{answer:?}"
    );
    assert_eq!(fetches.0.load(Ordering::SeqCst), 1);
}
