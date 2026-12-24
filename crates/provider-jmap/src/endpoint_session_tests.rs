//! What a connect does with a session it did not just read (cached, or handed over by the host),
//! and a gate the host's own calls share.

use std::{io::Write, net::TcpListener, sync::Mutex, time::Duration};

use engine_core::error::FailureClass;
use engine_http::test_server::read_request_blocking;
use engine_provider::CredentialFailureKind;
use serde_json::{Value, json};

use super::{
    tests::{http, source},
    *,
};
use crate::{JmapEndpointConfig, Request, capability};

/// A server that serves its session documents in turn, the last one from then on.
struct Server {
    base: String,
    paths: Arc<Mutex<Vec<String>>>,
}

impl Server {
    fn serving(documents: Vec<Value>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let paths = Arc::new(Mutex::new(Vec::new()));
        let asked = Arc::clone(&paths);
        std::thread::spawn(move || {
            let mut documents = documents.into_iter().peekable();
            let mut current = Value::Null;
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let text = String::from_utf8_lossy_owned(read_request_blocking(&mut stream));
                let path = text.split_whitespace().nth(1).unwrap_or_default();
                asked.lock().unwrap().push(path.to_owned());
                if path == "/.well-known/jmap" {
                    current = documents.next().unwrap_or(current);
                }
                let _ = stream.write_all(http("200 OK", &[], &current.to_string()).as_bytes());
            }
        });
        Self { base, paths }
    }

    fn endpoint(&self) -> JmapEndpoint {
        let agent = engine_http::test_server::user_agent();
        JmapEndpoint::new(JmapEndpointConfig::new(&self.base, agent)).expect("an endpoint")
    }

    /// How many requests it was sent.
    fn asked(&self) -> usize {
        self.paths.lock().unwrap().len()
    }
}

/// A session that lists `accounts`.
fn listing(accounts: &[&str]) -> Value {
    let listed = accounts.iter().map(|id| {
        (
            (*id).to_owned(),
            json!({ "name": id, "accountCapabilities": {} }),
        )
    });
    json!({
        "capabilities": { "urn:ietf:params:jmap:core": {}, "urn:ietf:params:jmap:mail": {} },
        "accounts": serde_json::Map::from_iter(listed),
        "primaryAccounts": { "urn:ietf:params:jmap:mail": accounts[0] },
        "apiUrl": "/api",
        "state": "s1"
    })
}

fn shared(endpoint: &JmapEndpoint, account: &str) -> JmapBinding {
    let handle = SharedAccountId::try_from(account).unwrap();
    endpoint.bind(source("a")).with_shared_account(handle)
}

/// The share was granted after the session was read, so the server knows the account and the
/// cached session does not.
#[tokio::test]
async fn an_account_shared_since_the_session_was_read_is_found() {
    let server = Server::serving(vec![listing(&["a"]), listing(&["a", "shared"])]);
    let endpoint = server.endpoint();
    endpoint.bind(source("a")).connect().await.unwrap();
    assert_eq!(server.asked(), 1);
    let client = shared(&endpoint, "shared").connect().await.unwrap();
    assert_eq!(client.session().bound_account().unwrap().id, "shared");
    assert_eq!(server.asked(), 2);
    shared(&endpoint, "shared").connect().await.unwrap();
    assert_eq!(server.asked(), 2, "the session read again is the one kept");
}

/// It is read again once, and one read for this connect not at all.
#[tokio::test]
async fn an_account_the_server_does_not_list_is_no_such_account() {
    let server = Server::serving(vec![listing(&["a"])]);
    let endpoint = server.endpoint();
    for asked in [1, 2] {
        let error = shared(&endpoint, "gone").connect().await.unwrap_err();
        assert!(matches!(error, JmapError::NoSuchAccount), "{error:?}");
        assert_eq!(error.failure_class(), FailureClass::Permanent);
        assert_eq!(server.asked(), asked);
    }
    endpoint.bind(source("a")).connect().await.unwrap();
    assert_eq!(
        server.asked(),
        2,
        "a session that lacks one account is still good"
    );
}

/// The session read again is no good, and the one there was still serves the credential's own
/// account without a request.
#[tokio::test]
async fn a_session_that_cannot_be_read_again_leaves_the_cached_one() {
    let server = Server::serving(vec![listing(&["a"]), json!({}), listing(&["a", "shared"])]);
    let endpoint = server.endpoint();
    endpoint.bind(source("a")).connect().await.unwrap();
    let error = shared(&endpoint, "shared").connect().await.unwrap_err();
    assert!(matches!(error, JmapError::Session(_)), "{error:?}");
    assert_eq!(server.asked(), 2);
    endpoint.bind(source("a")).connect().await.unwrap();
    assert_eq!(server.asked(), 2, "the cached session is still there");
    shared(&endpoint, "shared").connect().await.unwrap();
    assert_eq!(server.asked(), 3);
}

/// Signs its subject out of the endpoint it is given, as soon as the server serves a session.
#[derive(Default)]
struct SignsOut(Mutex<Option<JmapEndpoint>>);

impl ConnectObserver for SignsOut {
    fn step(&self, step: &ConnectStep<'_>) {
        if matches!(step, ConnectStep::Authenticated)
            && let Some(endpoint) = self.0.lock().unwrap().take()
        {
            endpoint.forget(source("a").subject());
        }
    }
}

/// A subject signed out while its session is read again is not remembered by that read.
#[tokio::test]
async fn a_session_read_again_does_not_bring_back_a_subject_that_signed_out() {
    let server = Server::serving(vec![listing(&["a"]), listing(&["a", "shared"])]);
    let signs_out = Arc::new(SignsOut::default());
    let agent = engine_http::test_server::user_agent();
    let config = JmapEndpointConfig::new(&server.base, agent);
    let endpoint = JmapEndpoint::new(config.with_connect_observer(signs_out.clone())).unwrap();
    endpoint.bind(source("a")).connect().await.unwrap();
    *signs_out.0.lock().unwrap() = Some(endpoint.clone());
    shared(&endpoint, "shared").connect().await.unwrap();
    assert_eq!(server.asked(), 2);
    endpoint.bind(source("a")).connect().await.unwrap();
    assert_eq!(server.asked(), 3, "nothing was kept for it");
}

#[tokio::test]
async fn a_malformed_session_is_another_failure_and_is_not_kept() {
    let server = Server::serving(vec![json!({}), listing(&["a"])]);
    let endpoint = server.endpoint();
    let error = shared(&endpoint, "a").connect().await.unwrap_err();
    assert!(matches!(error, JmapError::Session(_)), "{error:?}");
    assert_eq!(server.asked(), 1);
    shared(&endpoint, "a").connect().await.unwrap();
}

/// `document` as the host read it from `served_by`.
fn handed(document: Value, served_by: &str) -> Arc<SessionDocument> {
    Arc::new(SessionDocument::new(document, served_by).unwrap())
}

#[tokio::test]
async fn a_session_the_host_hands_over_is_not_read_again() {
    let server = Server::serving(vec![listing(&["read"])]);
    let endpoint = server.endpoint();
    let held = handed(listing(&["held"]), &format!("{}/session", server.base));
    let bind = || endpoint.bind(source("a"));
    let client = bind().with_session(held).connect().await.unwrap();
    assert_eq!(client.session().api_url(), format!("{}/api", server.base));
    // It is the subject's cached session now, and another subject's not at all.
    let again = bind().connect().await.unwrap();
    assert_eq!(again.session().mail_account_id().unwrap().as_str(), "held");
    assert_eq!(server.asked(), 0);
    let other = endpoint.bind(source("b")).connect().await.unwrap();
    assert_eq!(other.session().mail_account_id().unwrap().as_str(), "read");
    // What the endpoint has came from the server, so the host's is not asked for.
    let late = handed(listing(&["late"]), &server.base);
    let other = endpoint.bind(source("b")).with_session(late);
    let other = other.connect().await.unwrap();
    assert_eq!(other.session().mail_account_id().unwrap().as_str(), "read");
}

#[tokio::test]
async fn a_session_handed_over_without_the_account_is_read_from_the_server() {
    let server = Server::serving(vec![listing(&["a", "shared"])]);
    let endpoint = server.endpoint();
    let held = handed(listing(&["a"]), &server.base);
    let client = shared(&endpoint, "shared").with_session(held);
    client.connect().await.unwrap();
    assert_eq!(server.asked(), 1);
}

/// By the rules a session read here meets, and nothing of it is kept.
#[tokio::test]
async fn a_session_handed_over_is_checked_like_one_that_was_read() {
    let agent = engine_http::test_server::user_agent();
    let config = JmapEndpointConfig::new("https://jmap.test.local", agent);
    let endpoint = JmapEndpoint::new(config).unwrap();
    let connect = async |held| {
        let binding = endpoint.bind(source("a")).with_session(held);
        binding.connect().await
    };
    let unread = connect(handed(json!({}), "https://jmap.test.local/session")).await;
    assert!(matches!(unread, Err(JmapError::Session(_))), "{unread:?}");
    // Another server over plaintext: no redirect of a discovery would be followed there.
    let plain = connect(handed(listing(&["a"]), "http://other.test.local/session")).await;
    let refused = engine_provider::ProviderError::from(plain.unwrap_err());
    assert_eq!(
        refused.credential_failure(),
        Some(CredentialFailureKind::LedToInsecure)
    );
    // The same server over plaintext is taken over TLS, as such a redirect is.
    let kept = connect(handed(listing(&["a"]), "http://jmap.test.local/session")).await;
    let kept = kept.unwrap();
    assert_eq!(kept.session().api_url(), "https://jmap.test.local/api");
}

/// At a ceiling of one, the engine's call waits for the host's own to end.
#[tokio::test]
async fn a_gate_the_host_shares_holds_the_engines_calls_and_its_own_together() {
    let mut document = listing(&["a"]);
    document["capabilities"]["urn:ietf:params:jmap:core"] = json!({ "maxConcurrentRequests": 1 });
    let server = Server::serving(vec![document]);
    let gate = RequestGate::new();
    let binding = server.endpoint().bind(source("a")).with_gate(gate.clone());
    let client = binding.connect().await.unwrap();
    assert_eq!((gate.limit(), server.asked()), (Some(1), 1));

    let of_the_host = gate.acquire().await;
    let request = Request::new([capability::CORE]);
    let mut call = Box::pin(client.execute(&request));
    let early = tokio::time::timeout(Duration::from_millis(100), &mut call).await;
    assert!(early.is_err());
    assert_eq!(server.asked(), 1, "nothing was sent");
    drop(of_the_host);
    // The fake answers with no method response, which is after the wait all the same.
    let _ = call.await;
    assert_eq!(server.asked(), 2);
}
