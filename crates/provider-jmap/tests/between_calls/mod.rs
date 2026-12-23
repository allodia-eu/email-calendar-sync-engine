//! A proxy to the harness that has another client's change happen between two calls of one request.

use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

use crate::lost_answer::whole_request;

/// A proxy to `upstream` that adds `change`, a method and its arguments, right after the first call
/// of `method` it passes on, for the same account, and passes everything else as it is. The server
/// runs a request's calls in order, so the change is made there every time. Its origin.
pub(crate) async fn proxy(
    upstream: String,
    method: &'static str,
    change: (&'static str, Value),
) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let mut change = Some(change);
        while let Ok((mut client, _)) = listener.accept().await {
            let Some(mut request) = whole_request(&mut client).await else {
                continue;
            };
            if let Some(changed) = with_change(&request, method, change.as_ref()) {
                request = changed;
                change = None;
            }
            let mut server = TcpStream::connect(&upstream).await.unwrap();
            server.write_all(&request).await.unwrap();
            let mut answer = Vec::new();
            server.read_to_end(&mut answer).await.unwrap();
            let _ = client.write_all(&answer).await;
            let _ = client.shutdown().await;
        }
    });
    origin
}

fn with_change(
    request: &[u8],
    method: &str,
    change: Option<&(&'static str, Value)>,
) -> Option<Vec<u8>> {
    let (name, arguments) = change?;
    let split = request.windows(4).position(|w| w == b"\r\n\r\n")? + 4;
    let mut body: Value = serde_json::from_slice(&request[split..]).ok()?;
    let calls = body["methodCalls"].as_array_mut()?;
    let at = calls.iter().position(|call| call[0] == method)?;
    let mut arguments = arguments.clone();
    arguments["accountId"] = calls[at][1]["accountId"].clone();
    calls.insert(at + 1, json!([name, arguments, "another-client"]));
    let body = body.to_string();
    let head = std::str::from_utf8(&request[..split - 4]).unwrap();
    let length = format!("Content-Length: {}", body.len());
    let kept = head
        .lines()
        .filter(|line| !line.to_ascii_lowercase().starts_with("content-length:"));
    let head: Vec<&str> = kept.chain([length.as_str()]).collect();
    Some(format!("{}\r\n\r\n{body}", head.join("\r\n")).into_bytes())
}
