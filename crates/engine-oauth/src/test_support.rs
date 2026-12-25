//! What the unit tests share: a client that names no product, and a server that knows its own URL.

use std::{
    io::Write,
    net::TcpListener,
    sync::{Arc, Mutex},
};

use engine_http::test_server::{self, read_request_blocking, user_agent};
use engine_tls::TlsClientConfig;

use crate::{AddressPolicy, Discovery, TokenClient};

pub(crate) fn client() -> TokenClient {
    TokenClient::new(TlsClientConfig::bundled(), user_agent(), AddressPolicy::Any)
}

pub(crate) fn discovery() -> Discovery {
    Discovery::new(
        &TlsClientConfig::bundled(),
        &user_agent(),
        AddressPolicy::Any,
    )
    .expect("a client")
}

/// A JSON answer with `status`, such as `"200 OK"`.
pub(crate) fn json(status: &str, body: &str) -> String {
    test_server::reply(status, "application/json", body)
}

/// A server on loopback whose `answer` is given its base URL and each request. `""` closes the
/// connection unanswered. Returns the base URL and the requests as they came.
pub(crate) fn server(
    answer: impl Fn(&str, &str) -> String + Send + 'static,
) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("address"));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (own, record) = (base.clone(), Arc::clone(&seen));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let request = String::from_utf8_lossy(&read_request_blocking(&mut stream)).into_owned();
            let head = answer(&own, &request).replacen("\r\n", "\r\nConnection: close\r\n", 1);
            record.lock().expect("record").push(request);
            let _ = stream.write_all(head.as_bytes());
        }
    });
    (base, seen)
}

/// The path of a recorded request.
pub(crate) fn path(request: &str) -> &str {
    request.split(' ').nth(1).unwrap_or_default()
}

/// An answer as the token client hands it on.
pub(crate) fn reply(status: u16, body: &str) -> crate::http::Reply {
    crate::http::Reply {
        status: reqwest::StatusCode::from_u16(status).expect("a status"),
        headers: reqwest::header::HeaderMap::new(),
        body: body.as_bytes().to_vec(),
    }
}
