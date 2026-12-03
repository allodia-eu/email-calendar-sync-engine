//! Gated live, read-only: one `GraphEndpoint` serves two Microsoft accounts. Each lists its
//! own folders with its own token, interleaved; a token Graph refuses for A is replaced through
//! `replace` while B's requests carry B's token untouched.
//!
//! The offline suite (`src/endpoint_tests.rs`) asserts what each request carried; only Graph
//! says that two tokens read two mailboxes and that the garbage one is refused. Controls: the
//! two accounts' folder listings are compared (a personal and a work mailbox do not list the
//! same folder ids), and B's source must never be asked to replace.
//!
//! Nothing is printed but counts. Tokens come from the environment, never from a command line:
//!
//! ```sh
//! GRAPH_ACCESS_TOKEN_A=… GRAPH_ACCESS_TOKEN_B=… \
//!   cargo test -p provider-graph --test live_endpoint -- --nocapture
//! ```

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use engine_core::{
    ids::{AccountId, MailboxId},
    sync::Keyed,
};
use engine_provider::{
    Credential, CredentialRequest, CredentialSource, CredentialSubject, EndpointLimits, Provider,
    ProviderError,
};
use provider_graph::{GraphEndpoint, GraphProvider};

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|t| !t.is_empty())
}

/// A token Graph cannot have issued, shaped as one (three base64url parts).
const GARBAGE: &str = "eyJ0eXAiOiJKV1QifQ.eyJhdWQiOiJleGFtcGxlIn0.c2lnbmF0dXJl";

/// Answers `first` until asked to replace it, and `real` from then on; counts the replacements.
struct Source {
    subject: CredentialSubject,
    current: Mutex<String>,
    real: String,
    replaced: Mutex<usize>,
}

/// Holds real tokens, so `Debug` shows none.
impl std::fmt::Debug for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Source").finish_non_exhaustive()
    }
}

impl Source {
    fn new(subject: &str, first: &str, real: String) -> Arc<Self> {
        Arc::new(Self {
            subject: CredentialSubject::new(subject),
            current: Mutex::new(first.to_owned()),
            real,
            replaced: Mutex::new(0),
        })
    }

    fn replaced(&self) -> usize {
        *self.replaced.lock().unwrap()
    }
}

#[async_trait]
impl CredentialSource for Source {
    fn subject(&self) -> &CredentialSubject {
        &self.subject
    }

    async fn credential(&self, _: &CredentialRequest<'_>) -> Result<Credential, ProviderError> {
        Ok(Credential::bearer(self.current.lock().unwrap().clone()))
    }

    async fn replace(
        &self,
        _: &Credential,
        _: &CredentialRequest<'_>,
    ) -> Result<Option<Credential>, ProviderError> {
        *self.replaced.lock().unwrap() += 1;
        self.real.clone_into(&mut self.current.lock().unwrap());
        Ok(Some(Credential::bearer(self.real.clone())))
    }
}

/// The ids a listing returned, sorted. A failure panics with its class alone: a server's error
/// text can echo the account's content.
async fn folder_ids(provider: &GraphProvider) -> Vec<String> {
    let account = AccountId::try_from("live-endpoint").unwrap();
    let update = provider
        .sync_mailboxes(&account, None)
        .await
        .unwrap_or_else(|err| panic!("listing failed as {:?}", err.class()));
    assert!(update.is_snapshot());
    let mut ids: Vec<String> = update
        .update
        .changed()
        .iter()
        .map(|folder| format!("{:?}", folder.provider_key()))
        .collect();
    ids.sort();
    ids
}

#[tokio::test]
async fn live_two_accounts_on_one_endpoint_and_a_refusal_replaces_only_its_own_token() {
    let (Some(a), Some(b)) = (var("GRAPH_ACCESS_TOKEN_A"), var("GRAPH_ACCESS_TOKEN_B")) else {
        eprintln!("skipping live_endpoint: GRAPH_ACCESS_TOKEN_A or _B unset");
        return;
    };
    let endpoint = GraphEndpoint::graph(
        &engine_tls::TlsClientConfig::bundled(),
        &engine_http::RetryConfig::default(),
        &engine_http::test_server::user_agent(),
        EndpointLimits::new(),
    )
    .expect("endpoint");
    let inbox = MailboxId::try_from("inbox").unwrap();
    // A starts on a garbage token and is replaced by its real one; B is never refused.
    let source_a = Source::new("live-endpoint-a", GARBAGE, a.clone());
    let source_b = Source::new("live-endpoint-b", &b, b.clone());
    let provider_a = GraphProvider::new(
        endpoint.bind(Arc::clone(&source_a) as Arc<dyn CredentialSource>),
        inbox.clone(),
    );
    let provider_b = GraphProvider::new(
        endpoint.bind(Arc::clone(&source_b) as Arc<dyn CredentialSource>),
        inbox,
    );

    // Interleaved, so a shared header or cache would show.
    let first_b = folder_ids(&provider_b).await;
    let first_a = folder_ids(&provider_a).await;
    let second_b = folder_ids(&provider_b).await;
    let second_a = folder_ids(&provider_a).await;

    assert!(!first_a.is_empty() && !first_b.is_empty());
    assert!(first_a != first_b, "two accounts, two mailboxes");
    assert!(
        first_a == second_a && first_b == second_b,
        "an account's listing changed"
    );
    assert_eq!(
        source_a.replaced(),
        1,
        "A's garbage token was replaced once"
    );
    assert_eq!(source_b.replaced(), 0, "B's requests were never refused");
}
