//! What a connect does with a session it did not just read, when that session does not list the
//! account asked for.

use std::{io::Write, net::TcpListener, sync::Mutex};

use engine_core::error::FailureClass;
use engine_http::test_server::read_request_blocking;
use serde_json::json;

use super::{
    tests::{http, source},
    *,
};
use crate::JmapEndpointConfig;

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

#[tokio::test]
async fn a_malformed_session_is_another_failure_and_is_not_kept() {
    let server = Server::serving(vec![json!({}), listing(&["a"])]);
    let endpoint = server.endpoint();
    let error = shared(&endpoint, "a").connect().await.unwrap_err();
    assert!(matches!(error, JmapError::Session(_)), "{error:?}");
    assert_eq!(server.asked(), 1);
    shared(&endpoint, "a").connect().await.unwrap();
}
