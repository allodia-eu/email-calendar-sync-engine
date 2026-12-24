//! A proxy to the harness that loses the server's answer, and what the live suites that use it
//! share.

use core::time::Duration;
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use engine_core::ids::AccountId;
use provider_jmap::{Credentials, JmapConfig, JmapProvider};
use stalwart_harness::Harness;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::Notify,
};

pub(crate) const TTL: Duration = Duration::from_mins(5);

/// What the client gets in place of the server's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Instead {
    Nothing,
    HalfOfIt,
    Error(&'static str),
}

pub(crate) fn account() -> AccountId {
    AccountId::try_from("live").unwrap()
}

pub(crate) fn nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos()
}

pub(crate) async fn connect(base: &str, (user, password): (&str, &str)) -> JmapProvider {
    JmapProvider::connect(JmapConfig::new(
        base,
        Credentials::basic(user, password),
        engine_http::test_server::user_agent(),
    ))
    .await
    .expect("connect")
}

/// Holds the lost answer back: the exchange reports that the server has carried the request out,
/// and gives the client what it gets in place of the answer only once released.
#[derive(Clone, Default)]
pub(crate) struct Hold {
    carried_out: Arc<Notify>,
    released: Arc<Notify>,
}

impl Hold {
    /// Resolves once the server has answered the held request.
    pub(crate) async fn carried_out(&self) {
        self.carried_out.notified().await;
    }

    pub(crate) fn release(&self) {
        self.released.notify_one();
    }
}

/// [`proxy_holding`] with nothing held back.
pub(crate) async fn proxy(
    upstream: String,
    method: &'static str,
    instead: Instead,
) -> (String, Arc<AtomicUsize>) {
    proxy_holding(upstream, method, instead, None).await
}

/// A proxy to `upstream` that answers the first request naming `method` as `instead` says, once
/// the server has answered it in full, and passes every other exchange through. Its origin, and
/// how many requests named `method`.
pub(crate) async fn proxy_holding(
    upstream: String,
    method: &'static str,
    instead: Instead,
    hold: Option<Hold>,
) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&seen);
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            tokio::spawn(exchange(
                client,
                upstream.clone(),
                method,
                instead,
                hold.clone(),
                Arc::clone(&count),
            ));
        }
    });
    (origin, seen)
}

/// One request and its answer, on a connection to each side that ends with it.
async fn exchange(
    mut client: TcpStream,
    upstream: String,
    method: &str,
    instead: Instead,
    hold: Option<Hold>,
    count: Arc<AtomicUsize>,
) {
    let Some(request) = whole_request(&mut client).await else {
        return;
    };
    let text = String::from_utf8_lossy(&request);
    let first = text.contains(method) && count.fetch_add(1, Ordering::SeqCst) == 0;

    let mut server = TcpStream::connect(&upstream).await.unwrap();
    server.write_all(&request).await.unwrap();
    let mut answer = Vec::new();
    server.read_to_end(&mut answer).await.unwrap();
    assert!(!answer.is_empty(), "the server answered");
    if first {
        let told = String::from_utf8_lossy(&answer);
        assert!(
            told.starts_with("HTTP/1.1 200") && !told.contains(r#"["error","#),
            "the server carried the request out: {told}"
        );
        if let Some(hold) = hold {
            hold.carried_out.notify_one();
            hold.released.notified().await;
        }
        match instead {
            Instead::Nothing => answer.clear(),
            Instead::HalfOfIt => answer.truncate(answer.len() / 2 + head_end(&answer).unwrap() / 2),
            Instead::Error(status) => {
                answer =
                    format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .into_bytes();
            }
        }
    }
    let _ = client.write_all(&answer).await;
    let _ = client.shutdown().await;
}

/// The length of a message's head, its blank line included.
fn head_end(bytes: &[u8]) -> Option<usize> {
    bytes
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|at| at + 4)
}

/// The next request, asking for its connection to be closed after the answer, so the answer ends
/// where the connection does.
pub(crate) async fn whole_request(client: &mut TcpStream) -> Option<Vec<u8>> {
    let mut request = Vec::new();
    let mut chunk = vec![0_u8; 64 * 1024];
    loop {
        if let Some(head) = head_end(&request) {
            let text = String::from_utf8_lossy(&request[..head]).to_ascii_lowercase();
            let body = text
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .map_or(0, |length| length.trim().parse::<usize>().unwrap());
            if request.len() >= head + body {
                let line = request.windows(2).position(|w| w == b"\r\n").unwrap() + 2;
                request.splice(line..line, *b"Connection: close\r\n");
                return Some(request);
            }
        }
        match client.read(&mut chunk).await {
            Ok(0) | Err(_) => return None,
            Ok(read) => request.extend_from_slice(&chunk[..read]),
        }
    }
}

pub(crate) fn harness() -> Option<Harness> {
    let Some(harness) = Harness::from_env() else {
        eprintln!("skipping a live lost answer: STALWART_HTTP_ADDR unset");
        return None;
    };
    harness
        .wait_until_ready(Duration::from_secs(30))
        .expect("harness ready");
    Some(harness)
}
