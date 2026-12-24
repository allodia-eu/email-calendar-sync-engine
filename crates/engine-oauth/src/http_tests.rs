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

use engine_http::test_server::{SilentServer, held_until, reply};

use super::{Commit, Posted};
use crate::test_support::{client, json, server};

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
