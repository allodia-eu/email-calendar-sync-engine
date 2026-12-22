//! Replies that prove the server did not act on the request: one given before the request was
//! whole, and a refusal whose own body never finished.

use engine_provider::{HandOver, Unrecorded};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

use crate::{Exchange, RetryConfig, SendError, Sent, Throttle, send_retrying};

/// A request far larger than the socket buffers, so a server that reads its start and answers
/// has answered before the rest of it left.
const LARGE: usize = 32 * 1024 * 1024;

fn client() -> reqwest::Client {
    crate::client(
        &engine_tls::TlsClientConfig::bundled(),
        &crate::test_server::user_agent(),
    )
    .build()
    .expect("client")
}

/// A server that reads the start of one request, answers it with `status` and an empty body, and
/// holds the connection open without reading further.
async fn answers_early(status: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}/", listener.local_addr().expect("address"));
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept");
        let mut start = [0_u8; 1024];
        let _ = stream.read(&mut start).await;
        let head = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\n\r\n");
        let _ = stream.write_all(head.as_bytes()).await;
        std::future::pending::<()>().await;
    });
    url
}

async fn submit(url: &str, body: Vec<u8>, retry: &RetryConfig) -> (Result<Sent, SendError>, bool) {
    let hand_over = HandOver::new(&Unrecorded);
    let outcome = send_retrying(
        client().post(url).body(body),
        retry,
        Exchange::Submission(&hand_over),
    )
    .await;
    (outcome, hand_over.is_committed())
}

/// A server error says nothing about whether the request was carried out, unless the server gave
/// it before it had the whole request: then it was not.
#[tokio::test]
async fn a_server_error_before_the_request_was_whole_carried_nothing_out() {
    for status in [
        "503 Service Unavailable",
        "408 Request Timeout",
        "303 See Other",
    ] {
        let url = answers_early(status).await;
        let (outcome, committed) = submit(&url, vec![b'x'; LARGE], &RetryConfig::default()).await;
        assert!(!committed, "{status}: its end never left");
        let err = outcome.expect_err(status);
        assert!(!err.may_have_been_received(), "{status}: {err}");
        assert!(!err.is_decode(), "{status}: {err}");
        assert!(err.to_string().contains(&status[..3]), "{err}");
    }
    // A refusal stands as the server's own answer, wherever the request had got to.
    let url = answers_early("413 Content Too Large").await;
    let (outcome, _) = submit(&url, vec![b'x'; LARGE], &RetryConfig::default()).await;
    assert_eq!(outcome.expect("answered").status().as_u16(), 413);
}

/// A server error to a request that had left in full is handed back: the adapter reads it as an
/// unknown outcome.
#[tokio::test]
async fn a_server_error_to_a_whole_request_is_handed_back() {
    let url = answers_early("503 Service Unavailable").await;
    let (outcome, committed) = submit(&url, b"x".to_vec(), &RetryConfig::default()).await;
    assert!(committed);
    assert_eq!(outcome.expect("answered").status().as_u16(), 503);
}

/// A `4xx` is a refusal whether or not its body arrives whole, so losing the rest of it does not
/// leave the outcome open.
#[tokio::test]
async fn a_refusal_cut_short_is_still_a_refusal() {
    const READS: &[u16] = &[403];
    let cut = "HTTP/1.1 403 Forbidden\r\nContent-Length: 90\r\n\r\n{\"error\"".to_owned();
    let retry = RetryConfig::default()
        .classifying(std::sync::Arc::new((READS, |_: u16, _: &[u8]| {
            None::<Throttle>
        })));
    let (url, _) = crate::test_server::scripted(vec![cut.clone()]);
    let (outcome, _) = submit(&url, b"x".to_vec(), &retry).await;
    let err = outcome.expect_err("its body never ended");
    assert!(!err.may_have_been_received(), "{err}");

    // The same where the caller reads the body rather than the classifier.
    let (url, _) = crate::test_server::scripted(vec![cut]);
    let (outcome, _) = submit(&url, b"x".to_vec(), &RetryConfig::default()).await;
    let err = outcome
        .expect("a head")
        .text()
        .await
        .expect_err("cut short");
    assert!(!err.may_have_been_received(), "{err}");

    // A success cut short is no refusal.
    let cut = "HTTP/1.1 200 OK\r\nContent-Length: 90\r\n\r\n{\"id\"".to_owned();
    let (url, _) = crate::test_server::scripted(vec![cut]);
    let (outcome, _) = submit(&url, b"x".to_vec(), &RetryConfig::default()).await;
    let err = outcome
        .expect("a head")
        .bytes()
        .await
        .expect_err("cut short");
    assert!(err.may_have_been_received(), "{err}");
    // Nor is it a body that did not decode, which no retry of a read would fix.
    assert!(!err.is_decode(), "{err}");
}
