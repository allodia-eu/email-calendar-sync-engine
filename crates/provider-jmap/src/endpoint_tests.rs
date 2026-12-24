//! One endpoint, several subjects: each has a session, a credential and a gate of its own, and
//! a cached session costs no request. The fake answers by the `Authorization` it is sent, and
//! counts what it served.

use std::{
    fmt::Write as _,
    io::Write,
    net::TcpListener,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use engine_http::test_server::{authorization, read_request_blocking};
use engine_provider::{Credential, CredentialSource, CredentialSubject, EndpointLimits};
use serde_json::json;

use crate::{JmapClient, JmapEndpoint, JmapEndpointConfig, JmapError, Request, capability};

/// An HTTP/1.1 reply that closes the connection, so each request is served on its own.
pub(super) fn http(status_line: &str, headers: &[(&str, &str)], body: &str) -> String {
    let mut extra = String::new();
    for (name, value) in headers {
        let _ = write!(extra, "{name}: {value}\r\n");
    }
    format!(
        "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n{body}",
        body.len()
    )
}

/// What the fake answers a call with: the `sessionState` it reports, or a refusal.
#[derive(Clone, Copy)]
enum Api {
    State(&'static str),
    Refused,
}

struct Fake {
    base: String,
    sessions: Arc<AtomicUsize>,
    seen: Arc<Mutex<Vec<(String, String)>>>,
    api: Arc<Mutex<Api>>,
    /// Whether the session document leaves out its `state`.
    stateless: Arc<std::sync::atomic::AtomicBool>,
}

impl Fake {
    fn serve() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let sessions = Arc::new(AtomicUsize::new(0));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let api = Arc::new(Mutex::new(Api::State("s1")));
        let stateless = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (count, record, behaviour, omit) = (
            Arc::clone(&sessions),
            Arc::clone(&seen),
            Arc::clone(&api),
            Arc::clone(&stateless),
        );
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let text = String::from_utf8_lossy_owned(read_request_blocking(&mut stream));
                let path = text
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_owned();
                let token = authorization(&text).unwrap_or_default();
                record.lock().unwrap().push((path.clone(), token.clone()));
                let user = token.trim_start_matches("Bearer token-").to_owned();
                let reply = if path == "/.well-known/jmap" {
                    count.fetch_add(1, Ordering::SeqCst);
                    let limit = if user == "a" { 1 } else { 8 };
                    let mut document = json!({
                            "capabilities": {
                                "urn:ietf:params:jmap:core": { "maxConcurrentRequests": limit },
                                "urn:ietf:params:jmap:mail": {}
                            },
                            "primaryAccounts": { "urn:ietf:params:jmap:mail": format!("acct-{user}") },
                            "apiUrl": format!("/api-{user}"),
                            "state": "s1"
                    });
                    if omit.load(Ordering::SeqCst) {
                        document.as_object_mut().unwrap().remove("state");
                    }
                    http("200 OK", &[], &document.to_string())
                } else {
                    match *behaviour.lock().unwrap() {
                        Api::State(state) => http(
                            "200 OK",
                            &[],
                            &json!({ "methodResponses": [], "sessionState": state }).to_string(),
                        ),
                        Api::Refused => {
                            http("401 Unauthorized", &[("WWW-Authenticate", "Bearer")], "no")
                        }
                    }
                };
                let _ = stream.write_all(reply.as_bytes());
            }
        });
        Self {
            base,
            sessions,
            seen,
            api,
            stateless,
        }
    }

    fn endpoint(&self, limits: EndpointLimits) -> JmapEndpoint {
        JmapEndpoint::new(
            JmapEndpointConfig::new(&self.base, engine_http::test_server::user_agent())
                .with_limits(limits),
        )
        .expect("an endpoint")
    }

    fn sessions(&self) -> usize {
        self.sessions.load(Ordering::SeqCst)
    }

    fn api_calls_by(&self, user: &str) -> Vec<String> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|(path, _)| path == &format!("/api-{user}"))
            .map(|(_, token)| token.clone())
            .collect()
    }
}

/// A subject `user` whose credential is `token-<user>`.
pub(super) fn source(user: &str) -> Arc<dyn CredentialSource> {
    Arc::new(engine_provider::FixedCredential::new(
        CredentialSubject::new(user),
        Credential::bearer(format!("token-{user}")),
    ))
}

async fn connect(endpoint: &JmapEndpoint, user: &str) -> JmapClient {
    endpoint
        .bind(source(user))
        .connect()
        .await
        .expect("connected")
}

async fn call(client: &JmapClient) -> Result<(), JmapError> {
    client
        .execute(&Request::new([capability::CORE]))
        .await
        .map(|_| ())
}

#[tokio::test]
async fn two_subjects_on_one_endpoint_each_have_their_own_session_and_credential() {
    let fake = Fake::serve();
    let endpoint = fake.endpoint(EndpointLimits::new());
    let a = connect(&endpoint, "a").await;
    let b = connect(&endpoint, "b").await;
    assert!(a.session().api_url().ends_with("/api-a"));
    assert!(b.session().api_url().ends_with("/api-b"));
    call(&a).await.unwrap();
    call(&b).await.unwrap();
    call(&a).await.unwrap();
    assert_eq!(fake.api_calls_by("a"), ["Bearer token-a", "Bearer token-a"]);
    assert_eq!(fake.api_calls_by("b"), ["Bearer token-b"]);
}

#[tokio::test]
async fn a_cached_session_makes_no_request() {
    let fake = Fake::serve();
    let endpoint = fake.endpoint(EndpointLimits::new());
    connect(&endpoint, "a").await;
    let before = fake.seen.lock().unwrap().len();
    let again = connect(&endpoint, "a").await;
    assert_eq!(fake.sessions(), 1);
    assert_eq!(fake.seen.lock().unwrap().len(), before, "nothing was sent");
    assert!(again.session().api_url().ends_with("/api-a"));
}

#[tokio::test]
async fn a_changed_session_state_drops_that_subjects_entry_only() {
    let fake = Fake::serve();
    let endpoint = fake.endpoint(EndpointLimits::new());
    let a = connect(&endpoint, "a").await;
    connect(&endpoint, "b").await;
    assert_eq!(fake.sessions(), 2);
    *fake.api.lock().unwrap() = Api::State("s2");
    call(&a).await.unwrap();
    connect(&endpoint, "b").await;
    assert_eq!(fake.sessions(), 2, "B's entry was left alone");
    connect(&endpoint, "a").await;
    assert_eq!(fake.sessions(), 3, "A's was fetched again");
}

#[tokio::test]
async fn a_refused_credential_drops_that_subjects_entry_only() {
    let fake = Fake::serve();
    let endpoint = fake.endpoint(EndpointLimits::new());
    let a = connect(&endpoint, "a").await;
    connect(&endpoint, "b").await;
    *fake.api.lock().unwrap() = Api::Refused;
    assert!(call(&a).await.is_err());
    connect(&endpoint, "b").await;
    assert_eq!(fake.sessions(), 2, "B's entry was left alone");
    connect(&endpoint, "a").await;
    assert_eq!(fake.sessions(), 3, "A's was fetched again");
}

#[tokio::test]
async fn a_subjects_ceiling_is_its_own() {
    let fake = Fake::serve();
    let endpoint = fake.endpoint(EndpointLimits::new());
    let a = connect(&endpoint, "a").await;
    let b = connect(&endpoint, "b").await;
    assert_eq!(a.gate_limit(), Some(1));
    assert_eq!(b.gate_limit(), Some(8), "A's limit is not B's");
}

#[tokio::test]
async fn a_subject_evicted_by_the_limits_is_fetched_again() {
    let fake = Fake::serve();
    let endpoint = fake.endpoint(EndpointLimits::new().with_max_subjects(1));
    connect(&endpoint, "a").await;
    connect(&endpoint, "b").await;
    connect(&endpoint, "a").await;
    assert_eq!(fake.sessions(), 3);
}

#[tokio::test]
async fn a_forgotten_subject_is_fetched_again() {
    let fake = Fake::serve();
    let endpoint = fake.endpoint(EndpointLimits::new());
    connect(&endpoint, "a").await;
    endpoint.forget(&CredentialSubject::new("a"));
    connect(&endpoint, "a").await;
    assert_eq!(fake.sessions(), 2);
}

#[tokio::test]
async fn a_session_that_names_no_state_is_not_dropped_by_every_response() {
    let fake = Fake::serve();
    fake.stateless.store(true, Ordering::SeqCst);
    let endpoint = fake.endpoint(EndpointLimits::new());
    let a = connect(&endpoint, "a").await;
    call(&a).await.unwrap();
    connect(&endpoint, "a").await;
    assert_eq!(
        fake.sessions(),
        1,
        "a response's state is no change to an unknown one"
    );
}

#[tokio::test]
async fn a_session_a_client_holds_is_not_evicted_by_the_cap() {
    let fake = Fake::serve();
    let endpoint = fake.endpoint(EndpointLimits::new().with_max_subjects(1));
    let a = connect(&endpoint, "a").await;
    connect(&endpoint, "b").await;
    connect(&endpoint, "a").await;
    assert_eq!(fake.sessions(), 2, "A, in use, kept its entry");
    drop(a);
}

#[tokio::test]
async fn a_stale_client_does_not_drop_the_entry_that_replaced_its_own() {
    let fake = Fake::serve();
    let endpoint = fake.endpoint(EndpointLimits::new());
    let old = connect(&endpoint, "a").await;
    endpoint.forget(&CredentialSubject::new("a"));
    let _new = connect(&endpoint, "a").await;
    assert_eq!(fake.sessions(), 2);
    *fake.api.lock().unwrap() = Api::Refused;
    assert!(call(&old).await.is_err());
    *fake.api.lock().unwrap() = Api::State("s1");
    connect(&endpoint, "a").await;
    assert_eq!(fake.sessions(), 2, "the newer entry was kept");
}
