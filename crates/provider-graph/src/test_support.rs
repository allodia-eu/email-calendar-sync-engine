//! Offline test helpers: a fixture-routing fake [`GraphTransport`] so the fetch
//! and provider orchestration run against the captured real responses without
//! network. Shared by the `fetch` and `provider` test modules.

use std::sync::{Arc, Mutex, OnceLock};

use async_trait::async_trait;
use engine_tls::TlsClientConfig;
use serde_json::Value;

use crate::{
    error::GraphError,
    transport::{GraphClient, GraphTransport},
};

/// A shared bundled TLS config for tests that build a real transport. The offline
/// tests drive it over the plaintext replay server, so trust is never actually
/// exercised — this just satisfies the constructor.
pub(crate) fn tls() -> &'static TlsClientConfig {
    static TLS: OnceLock<TlsClientConfig> = OnceLock::new();
    TLS.get_or_init(TlsClientConfig::bundled)
}

/// A throttling policy for tests that build a real transport. No offline route answers
/// `429`, so nothing here ever waits.
///
/// **A fresh one per call, deliberately.** A `RetryConfig` carries an `engine_http::RequestGate`,
/// and a shared config is a shared gate — which the transport then narrows to this server's
/// per-account ceiling. One `OnceLock` here would put every test in the binary inside one
/// account's ceiling and make them wait on each other, which is exactly the scope error the
/// gate exists to prevent, reproduced in the test helper.
pub(crate) fn retry() -> engine_http::RetryConfig {
    engine_http::RetryConfig::default()
}

/// The product tests name in every request.
pub(crate) fn user_agent() -> engine_http::UserAgent {
    engine_http::test_server::user_agent()
}

/// What a fake route answers with: a fixture body, or an HTTP status plus the Graph error
/// envelope to fail with. The failing form exists so a recovery path can be driven offline —
/// notably Graph answering `410 SyncStateNotFound` once a stored deltaLink has aged out.
pub(crate) type FakeRoute = Result<Value, (u16, Value)>;

/// Returns the first routed answer whose key is a substring of the requested URL.
struct Fake {
    routes: Vec<(String, FakeRoute)>,
    /// URLs fetched without the OAuth token, so a test can assert that an off-origin
    /// photo URI never carries the account's credentials.
    unauthenticated: Mutex<Vec<String>>,
    /// Every `(url, Prefer)` pair asked for, so a test can assert *which zone* a calendar
    /// read requested — the fake answers the same fixture whatever the header says, so
    /// nothing else here could tell a right header from a wrong one.
    prefers: PreferLog,
    /// Every request, as `(method, url, body)`, so a write test can assert what was sent
    /// even though the answer is canned.
    requests: RequestLog,
}

/// The `(method, url, body)` of every request a fake received, in order.
pub(crate) type RequestLog = Arc<Mutex<Vec<(&'static str, String, Option<Value>)>>>;

/// The `(url, Prefer)` pairs a fake was asked for, shared with the test that built it.
pub(crate) type PreferLog = Arc<Mutex<Vec<(String, Option<String>)>>>;

impl Fake {
    fn log(&self, method: &'static str, url: &str, body: &[u8]) {
        let body = (!body.is_empty()).then(|| serde_json::from_slice(body).unwrap_or(Value::Null));
        self.requests
            .lock()
            .expect("requests lock")
            .push((method, url.to_owned(), body));
    }

    fn route(&self, url: &str) -> Result<&FakeRoute, GraphError> {
        self.routes
            .iter()
            .find(|(key, _)| url.contains(key.as_str()))
            .map(|(_, answer)| answer)
            .ok_or_else(|| GraphError::protocol(format!("no fake route for {url}")))
    }
}

#[async_trait]
impl GraphTransport for Fake {
    async fn get_with_prefer(&self, url: &str, prefer: Option<&str>) -> Result<Value, GraphError> {
        self.prefers
            .lock()
            .expect("prefers lock")
            .push((url.to_owned(), prefer.map(str::to_owned)));
        GraphTransport::get(self, url).await
    }

    async fn get(&self, url: &str) -> Result<Value, GraphError> {
        self.log("GET", url, &[]);
        match self.route(url)? {
            Ok(doc) => Ok(doc.clone()),
            Err((status, body)) => Err(GraphError::status(*status, body.to_string())),
        }
    }

    async fn get_bytes(&self, url: &str) -> Result<Vec<u8>, GraphError> {
        // A raw route carries its bytes as a JSON string (the `$value` MIME); anything
        // else is serialized back to JSON bytes so the seam stays uniform.
        match self.route(url)? {
            Ok(Value::String(mime)) => Ok(mime.clone().into_bytes()),
            Ok(other) => Ok(other.to_string().into_bytes()),
            Err((status, body)) => Err(GraphError::status(*status, body.to_string())),
        }
    }

    async fn get_bytes_unauthenticated(&self, url: &str) -> Result<Vec<u8>, GraphError> {
        self.unauthenticated
            .lock()
            .expect("unauthenticated lock")
            .push(url.to_owned());
        GraphTransport::get_bytes(self, url).await
    }

    async fn post_with_prefer(
        &self,
        url: &str,
        content_type: &str,
        prefer: &str,
        body: Vec<u8>,
    ) -> Result<Option<Value>, GraphError> {
        self.prefers
            .lock()
            .expect("prefers lock")
            .push((url.to_owned(), Some(prefer.to_owned())));
        GraphTransport::post(self, url, content_type, body).await
    }

    async fn post(
        &self,
        url: &str,
        _content_type: &str,
        body: Vec<u8>,
    ) -> Result<Option<Value>, GraphError> {
        self.log("POST", url, &body);
        // Like every offline fake, the request body is ignored — a matched route's canned
        // answer is served regardless of what was sent (`AGENTS.md`); the *request shape*
        // (valid base64 MIME, `text/plain`) is asserted by the mock-server transport test
        // and the live test. A route to `Value::Null` models a 202/204 no-body action.
        match self.route(url)? {
            Ok(Value::Null) => Ok(None),
            Ok(doc) => Ok(Some(doc.clone())),
            Err((status, body)) => Err(GraphError::status(*status, body.to_string())),
        }
    }

    async fn patch(
        &self,
        url: &str,
        _content_type: &str,
        _if_match: Option<&str>,
        body: Vec<u8>,
    ) -> Result<Option<Value>, GraphError> {
        self.log("PATCH", url, &body);
        // Body/If-Match ignored (canned answer, `AGENTS.md`); the request shape is
        // asserted by the mock-server transport test and the live test.
        match self.route(url)? {
            Ok(Value::Null) => Ok(None),
            Ok(doc) => Ok(Some(doc.clone())),
            Err((status, body)) => Err(GraphError::status(*status, body.to_string())),
        }
    }

    async fn delete(&self, url: &str, _if_match: Option<&str>) -> Result<(), GraphError> {
        self.log("DELETE", url, &[]);
        match self.route(url)? {
            Ok(_) => Ok(()),
            Err((status, body)) => Err(GraphError::status(*status, body.to_string())),
        }
    }
}

/// Builds a [`GraphClient`] backed by URL-substring → fixture routes.
pub(crate) fn fake_client(routes: Vec<(&str, Value)>) -> GraphClient {
    fake_client_fallible(
        routes
            .into_iter()
            .map(|(key, doc)| (key, Ok(doc)))
            .collect(),
    )
}

/// Builds a [`GraphClient`] whose routes may *fail* with an HTTP status, so an error-recovery
/// path is drivable without a live server (see [`FakeRoute`]).
pub(crate) fn fake_client_fallible(routes: Vec<(&str, FakeRoute)>) -> GraphClient {
    fake_client_recording(routes).0
}

/// Like [`fake_client_fallible`], plus the log of what each request asked for in its
/// `Prefer` header.
pub(crate) fn fake_client_recording(routes: Vec<(&str, FakeRoute)>) -> (GraphClient, PreferLog) {
    let (client, prefers, _) = fake_client_logged(routes);
    (client, prefers)
}

/// Like [`fake_client_recording`], plus the log of every request's method, URL and body.
pub(crate) fn fake_client_logged(
    routes: Vec<(&str, FakeRoute)>,
) -> (GraphClient, PreferLog, RequestLog) {
    let routes = routes
        .into_iter()
        .map(|(key, answer)| (key.to_owned(), answer))
        .collect();
    let prefers: PreferLog = Arc::default();
    let requests: RequestLog = Arc::default();
    let client = GraphClient::with_transport(
        Box::new(Fake {
            routes,
            unauthenticated: Mutex::new(Vec::new()),
            prefers: Arc::clone(&prefers),
            requests: Arc::clone(&requests),
        }),
        "https://graph.test".to_owned(),
    );
    (client, prefers, requests)
}

/// Parses a fixture string into JSON.
pub(crate) fn json(fixture: &str) -> Value {
    serde_json::from_str(fixture).unwrap()
}

/// Spawns a deterministic fixture-replay HTTP server and returns its base URL.
///
/// Serves the first routed fixture whose key is a substring of the request path
/// (404 otherwise), over real HTTP — so a `GraphClient::with_base` drives the whole
/// stack (reqwest transport + URL rebasing + fetch orchestration) end-to-end in CI
/// without a live token. Routes are matched in order, so list the most specific
/// first. The background thread serves connections for the test's lifetime.
pub(crate) fn replay_server(routes: Vec<(&'static str, Value)>) -> String {
    use std::io::Write;
    let routes: Vec<(String, String)> = routes
        .into_iter()
        .map(|(key, doc)| (key.to_owned(), doc.to_string()))
        .collect();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let request = engine_http::test_server::read_request_blocking(&mut stream);
            let request = String::from_utf8_lossy(&request);
            let path = request
                .lines()
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
                .unwrap_or("");
            let response = match routes.iter().find(|(key, _)| path.contains(key.as_str())) {
                Some((_, body)) => format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                ),
                None => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    .to_owned(),
            };
            let _ = stream.write_all(response.as_bytes());
        }
    });
    format!("http://{addr}")
}

/// Spawns a one-shot HTTP server that **captures** the full request (headers + body,
/// read to `Content-Length`) and answers with `status`/`body`, returning its base URL
/// and a receiver for the captured request text.
///
/// The fixture-routing [`Fake`] and [`replay_server`] ignore the request body (like
/// every offline fake — `AGENTS.md`), so this is how a write test asserts the *shape*
/// of what the real reqwest transport actually sent (`POST`, `Content-Type`, the
/// base64 MIME body) without a live token.
pub(crate) fn capturing_server(
    status: &str,
    body: &str,
) -> (String, std::sync::mpsc::Receiver<String>) {
    use std::io::Write;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let request = engine_http::test_server::read_request_blocking(&mut stream);
            let request = String::from_utf8_lossy_owned(request);
            let _ = tx.send(request);
            let _ = stream.write_all(response.as_bytes());
        }
    });
    (format!("http://{addr}"), rx)
}

/// Decodes a standard RFC 4648 base64 string (test-only; the crate itself only
/// encodes), stopping at the first `=` padding — enough to read back a captured
/// `sendMail` MIME body.
pub(crate) fn base64_decode(text: &str) -> Vec<u8> {
    let value = |b: u8| match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    };
    let mut out = Vec::new();
    let (mut buffer, mut bits) = (0u32, 0u32);
    for &byte in text.trim().as_bytes() {
        if byte == b'=' {
            break;
        }
        let Some(v) = value(byte) else { continue };
        buffer = (buffer << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(u8::try_from((buffer >> bits) & 0xFF).expect("masked to a byte"));
        }
    }
    out
}

/// The routes for a full folder-list sync of the captured personal account: the
/// `msgfolderroot`, every well-known role alias, the folder list, and the `childFolders` of
/// every folder the list says has children — the tree walk is part of one folder sync, not an
/// extra step.
///
/// The account has no Sync Issues folder, and Graph answers its four aliases with the `404
/// ErrorFolderNotFound` it really sent; every other route answers.
pub(crate) fn folder_routes() -> Vec<(&'static str, FakeRoute)> {
    let not_found = json(include_str!(
        "../tests/fixtures/error/syncissues_not_found.json"
    ));
    let mut routes: Vec<(&'static str, FakeRoute)> = [
        "/mailFolders/syncissues",
        "/mailFolders/conflicts",
        "/mailFolders/localfailures",
        "/mailFolders/serverfailures",
    ]
    .into_iter()
    .map(|alias| (alias, Err((404, not_found.clone()))))
    .collect();
    routes.extend(
        answered_folder_routes()
            .into_iter()
            .map(|(key, doc)| (key, Ok(doc))),
    );
    routes
}

/// The routes of [`folder_routes`] that answer `200`, for a replay server, which answers every
/// other URL `404` as Graph answers the Sync Issues aliases of an account without that folder.
pub(crate) fn answered_folder_routes() -> Vec<(&'static str, Value)> {
    vec![
        (
            "/mailFolders/msgfolderroot",
            json(include_str!(
                "../tests/fixtures/wellknown/msgfolderroot.json"
            )),
        ),
        (
            "/mailFolders/inbox",
            json(include_str!("../tests/fixtures/wellknown/inbox.json")),
        ),
        (
            "/mailFolders/archive",
            json(include_str!("../tests/fixtures/wellknown/archive.json")),
        ),
        (
            "/mailFolders/drafts",
            json(include_str!("../tests/fixtures/wellknown/drafts.json")),
        ),
        (
            "/mailFolders/sentitems",
            json(include_str!("../tests/fixtures/wellknown/sentitems.json")),
        ),
        (
            "/mailFolders/deleteditems",
            json(include_str!(
                "../tests/fixtures/wellknown/deleteditems.json"
            )),
        ),
        (
            "/mailFolders/junkemail",
            json(include_str!("../tests/fixtures/wellknown/junkemail.json")),
        ),
        (
            "/mailFolders/conversationhistory",
            json(include_str!(
                "../tests/fixtures/wellknown/conversationhistory.json"
            )),
        ),
        (
            "/mailFolders?$top",
            json(include_str!("../tests/fixtures/mail/mailfolders.json")),
        ),
        (
            "/mailFolders/folder-archive/childFolders",
            json(include_str!(
                "../tests/fixtures/mail/mailfolders_children.json"
            )),
        ),
        (
            "/mailFolders/folder-extra-2/childFolders",
            json(include_str!(
                "../tests/fixtures/mail/mailfolders_grandchildren.json"
            )),
        ),
        (
            "/mailFolders/folder-extra-1/childFolders",
            json(include_str!(
                "../tests/fixtures/mail/mailfolders_children_hidden.json"
            )),
        ),
    ]
}
