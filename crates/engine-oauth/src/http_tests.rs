//! The token client's rules, over real sockets: the commit before the first byte, and one request
//! on one connection.

use std::{
    io::Read,
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};

use engine_http::test_server::{SilentServer, held_until, reply, user_agent};
use engine_tls::{TlsClientConfig, TlsPolicy};

use super::{Commit, Posted};
use crate::{
    AddressPolicy, TokenClient,
    test_support::{client, json, server},
};

fn url(base: &str) -> url::Url {
    url::Url::parse(&format!("{base}/token")).unwrap()
}

fn agreed() -> Commit {
    Box::pin(async { true })
}

/// A commit that counts how often it ran.
fn counted(count: &Arc<AtomicU32>, agrees: bool) -> Commit {
    let count = Arc::clone(count);
    Box::pin(async move {
        count.fetch_add(1, Ordering::SeqCst);
        agrees
    })
}

/// Reads what has arrived on `stream` within a moment.
fn arrived(stream: &mut TcpStream) -> usize {
    stream
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    stream.read(&mut [0_u8; 64]).unwrap_or(0)
}

#[tokio::test]
async fn the_commit_runs_on_a_connection_that_is_up_and_before_its_first_byte() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let accepted = Arc::new(Mutex::new(None));
    let slot = Arc::clone(&accepted);
    let commit: Commit = Box::pin(async move {
        let looked = tokio::task::spawn_blocking(move || {
            // The connection is there to accept, and nothing has been written to it.
            let (mut stream, _) = listener.accept().unwrap();
            let early = arrived(&mut stream);
            *slot.lock().unwrap() = Some(stream);
            early
        });
        assert_eq!(
            looked.await.unwrap(),
            0,
            "a byte went out before the commit"
        );
        true
    });
    let answer =
        tokio::spawn(async move { client().post(&url(&base), "a=b".to_owned(), commit).await });
    let read = tokio::task::spawn_blocking(move || {
        loop {
            if let Some(mut stream) = accepted.lock().unwrap().take() {
                stream.set_read_timeout(None).unwrap();
                let request = engine_http::test_server::read_request_blocking(&mut stream);
                std::io::Write::write_all(&mut stream, json("200 OK", "{}").as_bytes()).unwrap();
                return String::from_utf8(request).unwrap();
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    let request = read.await.unwrap();
    assert!(request.starts_with("POST /token "), "{request}");
    assert!(
        request
            .to_lowercase()
            .contains("content-type: application/x-www-form-urlencoded")
    );
    assert!(request.ends_with("a=b"), "{request}");
    assert!(matches!(answer.await.unwrap(), Posted::Reply(_)));
}

#[tokio::test]
async fn a_commit_that_fails_sends_nothing() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let count = Arc::new(AtomicU32::new(0));
    let posted = client()
        .post(&url(&base), "a=b".to_owned(), counted(&count, false))
        .await;
    assert!(matches!(posted, Posted::Withheld), "{posted:?}");
    assert_eq!(count.load(Ordering::SeqCst), 1);
    let (mut stream, _) = listener.accept().unwrap();
    assert_eq!(arrived(&mut stream), 0, "the connection closed unused");
    listener.set_nonblocking(true).unwrap();
    assert!(listener.accept().is_err(), "and no other was opened");
}

#[tokio::test]
async fn a_connection_that_does_not_come_up_commits_nothing() {
    let refused = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap()
    };
    // The second peer accepts and hangs up before TLS, so the connection is not up either.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let no_tls = format!("https://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || listener.incoming().for_each(drop));
    for base in [format!("http://{refused}"), no_tls] {
        let count = Arc::new(AtomicU32::new(0));
        let posted = client()
            .post(&url(&base), String::new(), counted(&count, true))
            .await;
        assert!(
            matches!(posted, Posted::Unreachable(_)),
            "{base}: {posted:?}"
        );
        assert_eq!(count.load(Ordering::SeqCst), 0, "{base}");
    }
}

#[tokio::test]
async fn a_redirect_is_an_answer_and_the_token_goes_nowhere_else() {
    let (base, seen) = server(|base, _| {
        format!(
            "HTTP/1.1 307 Temporary Redirect\r\nLocation: {base}/elsewhere\r\nContent-Length: 0\r\n\r\n"
        )
    });
    let posted = client()
        .post(&url(&base), "refresh_token=x".to_owned(), agreed())
        .await;
    assert!(
        matches!(&posted, Posted::Reply(reply) if reply.status == 307),
        "{posted:?}"
    );
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_request_left_unanswered_is_sent_once() {
    let (base, seen) = server(|_, _| String::new());
    let posted = client()
        .post(&url(&base), "refresh_token=x".to_owned(), agreed())
        .await;
    assert!(matches!(posted, Posted::NoAnswer(_)), "{posted:?}");
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn every_request_has_a_connection_of_its_own() {
    // The server offers to keep the connection, and answers whatever comes on it.
    let server = SilentServer::start(vec![json("200 OK", "{}"), json("200 OK", "{}")]).await;
    let (count, client) = (Arc::new(AtomicU32::new(0)), client());
    for _ in 0..2 {
        let posted = client
            .post(&url(server.url()), String::new(), counted(&count, true))
            .await;
        assert!(matches!(posted, Posted::Reply(_)), "{posted:?}");
    }
    assert_eq!(count.load(Ordering::SeqCst), 2, "one commit per connection");
}

#[tokio::test(start_paused = true)]
async fn a_silent_issuer_is_given_up_on_after_a_minute() {
    let server = SilentServer::start(Vec::new()).await;
    let (url, client) = (url(server.url()), client());
    let began = tokio::time::Instant::now();
    let posted = held_until(
        server.has_received(1),
        client.post(&url, String::new(), agreed()),
    )
    .await;
    assert!(matches!(posted, Posted::NoAnswer(_)), "{posted:?}");
    assert_eq!(began.elapsed().as_secs(), 60);
}

#[tokio::test]
async fn an_answer_cut_short_keeps_what_arrived() {
    let (base, _) = server(|_, _| {
        reply("200 OK", "application/json", r#"{"a":"b""#).replace("Length: 8", "Length: 500")
    });
    let posted = client().post(&url(&base), String::new(), agreed()).await;
    let Posted::Reply(reply) = posted else {
        panic!("{posted:?}");
    };
    assert_eq!(reply.body, br#"{"a":"b""#);
}

#[tokio::test]
async fn an_endless_answer_is_read_to_a_limit() {
    let (base, _) = server(|_, _| json("200 OK", &" ".repeat(3 * super::BODY)));
    let posted = client().post(&url(&base), String::new(), agreed()).await;
    let Posted::Reply(reply) = posted else {
        panic!("{posted:?}");
    };
    assert!(reply.body.len() < 2 * super::BODY);
}

#[test]
fn an_answer_hides_its_body() {
    let reply = crate::test_support::reply(200, "the-token");
    let raw = format!("{:?}", b"the-token");
    let dump = format!("{:?}", Posted::Reply(reply));
    assert!(!dump.contains("the-token") && !dump.contains(raw.trim_matches(['[', ']'])));
}

#[tokio::test]
async fn a_token_goes_to_no_private_address_where_the_host_says_so() {
    let (base, seen) = server(|_, _| json("200 OK", "{}"));
    let client = TokenClient::new(
        TlsClientConfig::bundled(),
        user_agent(),
        AddressPolicy::PublicOnly,
    );
    let count = Arc::new(AtomicU32::new(0));
    let named = base.replace("127.0.0.1", "localhost");
    for base in [base, named] {
        let posted = client
            .post(&url(&base), String::new(), counted(&count, true))
            .await;
        assert!(matches!(posted, Posted::Unreachable(_)), "{posted:?}");
    }
    assert_eq!(count.load(Ordering::SeqCst), 0);
    assert!(seen.lock().unwrap().is_empty());
}

/// A TLS server that speaks `protocol`, and what it has decrypted so far. It answers an HTTP/1.1
/// request once that has come.
async fn tls_server(protocol: &str) -> (TokenClient, url::Url, Arc<Mutex<Vec<u8>>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let made = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).unwrap();
    let certificate = made.cert.der().clone();
    let key = rustls::pki_types::PrivatePkcs8KeyDer::from(made.key_pair.serialize_der());
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![certificate.clone()], key.into())
        .unwrap();
    config.alpn_protocols = vec![protocol.as_bytes().to_vec()];
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = url(&format!("https://{}", listener.local_addr().unwrap()));
    let read = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&read);
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = acceptor.accept(stream).await.unwrap();
        let mut buffer = [0_u8; 1024];
        while let Ok(count @ 1..) = stream.read(&mut buffer).await {
            record.lock().unwrap().extend_from_slice(&buffer[..count]);
            if record.lock().unwrap().ends_with(b"form") {
                let answer = json("200 OK", "{}");
                stream.write_all(answer.as_bytes()).await.unwrap();
            }
        }
    });
    let tls = engine_tls::client_config(&TlsPolicy::pinned(vec![certificate])).unwrap();
    let client = TokenClient::new(tls, user_agent(), AddressPolicy::Any);
    (client, url, read)
}

/// Over TLS the connection is up when the handshake is over, and HTTP/2 greets first: neither its
/// greeting nor a byte of the request may come before the commit.
#[tokio::test]
async fn the_commit_runs_after_the_handshake_and_before_any_protocol() {
    for (protocol, first) in [("http/1.1", &b"POST "[..]), ("h2", b"PRI * HTTP/2.0")] {
        for agrees in [true, false] {
            let (client, url, read) = tls_server(protocol).await;
            let early = Arc::new(Mutex::new(None));
            let (look, slot) = (Arc::clone(&read), Arc::clone(&early));
            let commit: Commit = Box::pin(async move {
                tokio::time::sleep(Duration::from_millis(50)).await;
                *slot.lock().unwrap() = Some(look.lock().unwrap().len());
                agrees
            });
            let asking =
                tokio::spawn(async move { client.post(&url, "form".to_owned(), commit).await });
            if agrees {
                while !read.lock().unwrap().starts_with(first) {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                if protocol == "h2" {
                    asking.abort();
                } else {
                    let posted = asking.await.unwrap();
                    assert!(matches!(posted, Posted::Reply(_)), "{posted:?}");
                }
            } else {
                assert!(matches!(asking.await.unwrap(), Posted::Withheld));
                tokio::time::sleep(Duration::from_millis(50)).await;
                assert!(read.lock().unwrap().is_empty(), "{protocol}");
            }
            assert_eq!(*early.lock().unwrap(), Some(0), "{protocol}");
        }
    }
}
