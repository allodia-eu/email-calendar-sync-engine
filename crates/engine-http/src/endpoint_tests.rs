//! One endpoint, several subjects: what is shared, and what never is.

use std::sync::Arc;

use engine_provider::{
    Credential, CredentialFailure, CredentialSource, CredentialSubject, EndpointLimits,
    FixedCredential,
};
use reqwest::Url;

use crate::{
    AuthenticatedClient, Exchange, HttpEndpoint, RequestGate, RetryConfig, SendError, Unauthorized,
    test_server::{authorization, reply, scripted, user_agent},
};

#[derive(Debug)]
struct Failed;

impl From<SendError> for Failed {
    fn from(_: SendError) -> Self {
        Self
    }
}

impl From<CredentialFailure> for Failed {
    fn from(_: CredentialFailure) -> Self {
        Self
    }
}

fn source(subject: &str, token: &str) -> Arc<dyn CredentialSource> {
    Arc::new(FixedCredential::new(
        CredentialSubject::new(subject),
        Credential::bearer(token),
    ))
}

fn endpoint(base: &str) -> HttpEndpoint {
    HttpEndpoint::new(
        &engine_tls::TlsClientConfig::bundled(),
        &user_agent(),
        Url::parse(base).expect("a URL"),
        RetryConfig::default(),
        EndpointLimits::new(),
    )
    .expect("an endpoint")
}

async fn get(client: &AuthenticatedClient, url: &str) -> u16 {
    let request = client.get(url);
    let sent = client
        .send(
            request,
            Exchange::Ordinary,
            |builder, credential| match credential {
                Credential::Bearer { token, .. } => {
                    Ok::<_, Failed>(builder.bearer_auth(token.expose()))
                }
                _ => Err(Failed),
            },
            |_, _| Unauthorized::Final,
        )
        .await
        .expect("sent");
    sent.status().as_u16()
}

fn ok() -> String {
    reply("200 OK", "text/plain", "")
}

#[tokio::test]
async fn two_subjects_on_one_endpoint_each_present_their_own_credential() {
    let (url, seen) = scripted(vec![ok(), ok(), ok()]);
    let endpoint = endpoint(&url);
    let a = endpoint.bind(source("a", "token-a"));
    let b = endpoint.bind(source("b", "token-b"));
    assert_eq!(get(&a, &url).await, 200);
    assert_eq!(get(&b, &url).await, 200);
    assert_eq!(get(&a, &url).await, 200);
    let seen: Vec<_> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|r| authorization(r))
        .collect();
    assert_eq!(
        seen,
        [
            Some("Bearer token-a".to_owned()),
            Some("Bearer token-b".to_owned()),
            Some("Bearer token-a".to_owned())
        ]
    );
}

#[test]
fn a_subject_has_a_gate_of_its_own_and_binds_of_one_subject_share_it() {
    let endpoint = endpoint("http://127.0.0.1:1");
    let a1 = endpoint.bind(source("a", "x"));
    let a2 = endpoint.bind(source("a", "y"));
    let b = endpoint.bind(source("b", "z"));
    a1.gate().narrow_to(1);
    assert_eq!(a2.gate().limit(), Some(1), "one subject, one gate");
    assert_eq!(b.gate().limit(), None, "A's ceiling is not B's");
}

#[test]
fn a_forgotten_subject_gets_a_fresh_gate() {
    let endpoint = endpoint("http://127.0.0.1:1");
    endpoint.bind(source("a", "x")).gate().narrow_to(1);
    endpoint.forget(&CredentialSubject::new("a"));
    assert_eq!(endpoint.bind(source("a", "x")).gate().limit(), None);
}

#[test]
fn new_keeps_the_gate_the_host_chose() {
    let gate = RequestGate::new();
    gate.narrow_to(3);
    let client = AuthenticatedClient::new(
        &engine_tls::TlsClientConfig::bundled(),
        &user_agent(),
        Url::parse("http://127.0.0.1:1").unwrap(),
        source("a", "x"),
        RetryConfig::default().gated(gate),
    )
    .expect("a client");
    assert_eq!(client.gate().limit(), Some(3));
}

#[tokio::test]
async fn the_shared_client_keeps_no_cookie_between_users() {
    let set = "HTTP/1.1 200 OK\r\nSet-Cookie: session=secret\r\nContent-Length: 0\r\n\r\n";
    let (url, seen) = scripted(vec![set.to_owned(), ok()]);
    let endpoint = endpoint(&url);
    get(&endpoint.bind(source("a", "x")), &url).await;
    get(&endpoint.bind(source("b", "y")), &url).await;
    let seen = seen.lock().unwrap();
    assert!(
        !seen[1].to_ascii_lowercase().contains("cookie:"),
        "{}",
        seen[1]
    );
}

/// A keep-alive server: every request on one connection is answered without closing it.
/// Records `(connection, Authorization)` per request.
type Seen = Arc<std::sync::Mutex<Vec<(usize, Option<String>)>>>;

fn keep_alive() -> (String, Seen) {
    use std::io::Write;

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let record = Arc::clone(&seen);
    std::thread::spawn(move || {
        for (connection, stream) in listener.incoming().enumerate() {
            let Ok(mut stream) = stream else { break };
            let record = Arc::clone(&record);
            std::thread::spawn(move || {
                loop {
                    let text = String::from_utf8_lossy_owned(
                        crate::test_server::read_request_blocking(&mut stream),
                    );
                    if text.is_empty() {
                        return;
                    }
                    record
                        .lock()
                        .unwrap()
                        .push((connection, authorization(&text)));
                    if stream
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                        .is_err()
                    {
                        return;
                    }
                }
            });
        }
    });
    (url, seen)
}

#[tokio::test]
async fn users_interleaved_on_one_pooled_connection_each_present_only_their_own_credential() {
    let (url, seen) = keep_alive();
    let endpoint = endpoint(&url);
    let a = endpoint.bind(source("a", "token-a"));
    let b = endpoint.bind(source("b", "token-b"));
    for _ in 0..3 {
        assert_eq!(get(&a, &url).await, 200);
        assert_eq!(get(&b, &url).await, 200);
    }
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 6);
    let connections: std::collections::HashSet<_> = seen.iter().map(|(c, _)| *c).collect();
    assert_eq!(
        connections.len(),
        1,
        "the control: one socket served both users"
    );
    for (index, (_, token)) in seen.iter().enumerate() {
        let want = if index % 2 == 0 {
            "Bearer token-a"
        } else {
            "Bearer token-b"
        };
        assert_eq!(token.as_deref(), Some(want), "request {index}");
    }
}

#[test]
fn racing_first_binds_of_one_subject_share_one_gate() {
    let endpoint = Arc::new(endpoint("http://127.0.0.1:1/"));
    let handles: Vec<_> = (0..16)
        .map(|_| {
            let endpoint = Arc::clone(&endpoint);
            std::thread::spawn(move || endpoint.bind(source("a", "token-a")))
        })
        .collect();
    let clients: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    clients[0].gate().narrow_to(1);
    for client in &clients {
        assert_eq!(client.gate().limit(), Some(1), "one subject, one gate");
    }
}

#[tokio::test(start_paused = true)]
async fn a_gate_a_client_holds_outlives_the_idle_ttl() {
    let endpoint = HttpEndpoint::new(
        &engine_tls::TlsClientConfig::bundled(),
        &user_agent(),
        Url::parse("http://127.0.0.1:1/").unwrap(),
        RetryConfig::default(),
        EndpointLimits::new().with_idle_ttl(std::time::Duration::from_secs(60)),
    )
    .unwrap();
    let held = endpoint.bind(source("a", "token-a"));
    tokio::time::advance(std::time::Duration::from_secs(600)).await;
    held.gate().narrow_to(2);
    let later = endpoint.bind(source("a", "token-a"));
    assert_eq!(later.gate().limit(), Some(2), "one subject, one gate");
}
