//! Shared test fakes for the offline suites (one place instead of a copy per
//! module). Compiled only under `cfg(test)`.

use std::sync::{Mutex, MutexGuard};

use async_trait::async_trait;

use crate::{
    error::CalDavError,
    target::Target,
    transport::{DavExecutor, DavMethod, HttpResponse, Precondition, WriteRequest},
};

/// A fake [`DavExecutor`] that replays canned responses in request order and
/// records each request's `(method, href)` for assertions. Reads and writes draw
/// from the **same** response queue, so a mixed read/write flow replays in order;
/// each write's full [`WriteRequest`] is captured for header/body assertions.
pub(crate) struct Replay {
    responses: Mutex<Vec<HttpResponse>>,
    seen: Mutex<Vec<(DavMethod, String)>>,
    reads: Mutex<Vec<(DavMethod, String, String, String)>>,
    writes: Mutex<Vec<WriteRequest>>,
    /// The home this fake settled on, when a test gives it an origin to read ids against.
    home: Option<String>,
}

impl Replay {
    /// Replays the given responses, in order.
    pub(crate) fn new(responses: Vec<HttpResponse>) -> Self {
        Self {
            responses: Mutex::new(responses),
            seen: Mutex::new(Vec::new()),
            reads: Mutex::new(Vec::new()),
            writes: Mutex::new(Vec::new()),
            home: None,
        }
    }

    /// This fake with an origin: hrefs resolve onto `origin` and ids are read against it, as the
    /// live client does once discovery settles (`origin` is `https://host/`).
    pub(crate) fn with_home(mut self, origin: &str) -> Self {
        self.home = Some(origin.to_owned());
        self
    }

    /// The `(method, href)` of each request received so far.
    pub(crate) fn seen(&self) -> MutexGuard<'_, Vec<(DavMethod, String)>> {
        self.seen.lock().expect("seen lock")
    }

    /// The full [`WriteRequest`] of each write (`PUT`/`DELETE`) received so far.
    pub(crate) fn writes(&self) -> MutexGuard<'_, Vec<WriteRequest>> {
        self.writes.lock().expect("writes lock")
    }

    /// Full read requests `(method, href, depth, body)`.
    pub(crate) fn reads(&self) -> MutexGuard<'_, Vec<(DavMethod, String, String, String)>> {
        self.reads.lock().expect("reads lock")
    }
}

#[async_trait]
impl DavExecutor for Replay {
    fn href_context(&self) -> engine_core::dav_href::HrefContext {
        self.home
            .as_deref()
            .and_then(|home| engine_core::dav_href::HrefContext::at_home(home).ok())
            .unwrap_or_default()
    }

    fn absolute(&self, href: &str) -> String {
        match self
            .home
            .as_deref()
            .and_then(|home| reqwest::Url::parse(home).ok())
        {
            Some(base) => base
                .join(href)
                .map_or_else(|_| href.to_owned(), String::from),
            None => href.to_owned(),
        }
    }

    async fn send(
        &self,
        method: DavMethod,
        target: Target<'_>,
        depth: &str,
        body: String,
    ) -> Result<HttpResponse, CalDavError> {
        let href = target.as_str();
        self.seen
            .lock()
            .expect("seen lock")
            .push((method, href.to_owned()));
        self.reads.lock().expect("reads lock").push((
            method,
            href.to_owned(),
            depth.to_owned(),
            body,
        ));
        Ok(self.responses.lock().expect("responses lock").remove(0))
    }

    async fn send_write(&self, request: WriteRequest) -> Result<HttpResponse, CalDavError> {
        if request.method == DavMethod::Post {
            // The shape of a free/busy question (RFC 6638 §5): an unconditional `text/calendar`
            // `REQUEST` carrying a `VFREEBUSY`.
            assert!(
                request
                    .content_type
                    .is_some_and(|kind| kind.starts_with("text/calendar; method=REQUEST")),
                "a POST states its calendar content type"
            );
            assert_eq!(request.precondition, Precondition::None);
            assert!(
                request.href.as_str().ends_with("/outbox/"),
                "a POST goes to the scheduling outbox"
            );
            assert!(
                request.body.contains("\r\nORGANIZER:mailto:"),
                "a request names its organiser"
            );
            assert!(request.body.contains("METHOD:REQUEST\r\nBEGIN:VFREEBUSY"));
        }
        self.seen
            .lock()
            .expect("seen lock")
            .push((request.method, request.href.as_str().to_owned()));
        self.writes.lock().expect("writes lock").push(request);
        Ok(self.responses.lock().expect("responses lock").remove(0))
    }
}

/// Lets a test keep a shared handle to the fake after it is moved into a provider
/// (which takes an owned `Box<dyn DavExecutor>`): clone the `Arc` into the provider
/// and inspect [`Replay::writes`]/[`Replay::seen`] afterwards.
#[async_trait]
impl DavExecutor for std::sync::Arc<Replay> {
    fn href_context(&self) -> engine_core::dav_href::HrefContext {
        (**self).href_context()
    }

    fn absolute(&self, href: &str) -> String {
        (**self).absolute(href)
    }

    async fn send(
        &self,
        method: DavMethod,
        target: Target<'_>,
        depth: &str,
        body: String,
    ) -> Result<HttpResponse, CalDavError> {
        (**self).send(method, target, depth, body).await
    }

    async fn send_write(&self, request: WriteRequest) -> Result<HttpResponse, CalDavError> {
        (**self).send_write(request).await
    }
}

/// A `207 Multi-Status` response carrying `body`.
pub(crate) fn ok(body: &str) -> HttpResponse {
    HttpResponse {
        status: 207,
        body: body.to_owned(),
        location: None,
        etag: None,
        dav: None,
        retry_after: None,
    }
}

/// A write response: `status`, an optional new `ETag` header, no body.
pub(crate) fn wrote(status: u16, etag: Option<&str>) -> HttpResponse {
    HttpResponse {
        status,
        body: String::new(),
        location: None,
        etag: etag.map(str::to_owned),
        dav: None,
        retry_after: None,
    }
}

/// An `OPTIONS` response: `200`, no body, and the `DAV` compliance-class header the
/// server advertised (RFC 4918 §10.1).
pub(crate) fn options(dav: Option<&str>) -> HttpResponse {
    HttpResponse {
        status: 200,
        body: String::new(),
        location: None,
        etag: None,
        dav: dav.map(str::to_owned),
        retry_after: None,
    }
}

/// An arbitrary HTTP response used to drive status-dependent recovery.
pub(crate) fn status(status: u16, body: &str) -> HttpResponse {
    HttpResponse {
        status,
        body: body.to_owned(),
        location: None,
        etag: None,
        dav: None,
        retry_after: None,
    }
}

/// A blocking mock HTTP server answering one canned response per connection — the
/// same shape `provider-jmap`'s tests use.
pub(crate) fn mock_server(responses: Vec<String>) -> String {
    mock_server_bytes(responses.into_iter().map(String::into_bytes).collect())
}

pub(crate) fn mock_server_bytes(responses: Vec<Vec<u8>>) -> String {
    use std::io::Write;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("local addr");
    std::thread::spawn(move || {
        for response in responses {
            let (mut stream, _) = listener.accept().expect("accept");
            let _ = engine_http::test_server::read_request_blocking(&mut stream);
            let _ = stream.write_all(&response);
        }
    });
    format!("http://{addr}")
}

/// Serves canned responses and hands back every request as it arrived (head and body), so a
/// test can assert on the headers that actually went out (notably `Authorization`).
pub(crate) fn mock_server_capturing(
    responses: Vec<String>,
) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    use std::io::Write;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("local addr");
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = std::sync::Arc::clone(&seen);
    std::thread::spawn(move || {
        for response in responses {
            let (mut stream, _) = listener.accept().expect("accept");
            let request = engine_http::test_server::read_request_blocking(&mut stream);
            sink.lock()
                .expect("seen lock")
                .push(String::from_utf8_lossy_owned(request));
            let _ = stream.write_all(response.as_bytes());
        }
    });
    (format!("http://{addr}"), seen)
}

/// A `207 Multi-Status` answer carrying `body`.
pub(crate) fn multistatus(body: &str) -> String {
    format!(
        "HTTP/1.1 207 Multi-Status\r\nContent-Type: application/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// The `OPTIONS` answer `connect` consumes after discovery: a `DAV` compliance-class
/// header and no body (RFC 4918 §10.1).
pub(crate) fn options_response(dav: &str) -> String {
    format!("HTTP/1.1 200 OK\r\nDAV: {dav}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
}

/// A `307` sending the request on to `location`.
pub(crate) fn redirect(location: &str) -> String {
    format!(
        "HTTP/1.1 307 Temporary Redirect\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
}

/// The canonical href of `raw`, as an adapter with no home reads it: a collection when it ends in
/// a slash, a member otherwise.
pub(crate) fn dav(raw: &str) -> engine_core::dav_href::DavHref {
    let cx = engine_core::dav_href::HrefContext::unbound();
    if raw.ends_with('/') {
        engine_core::dav_href::DavHref::collection(raw, &cx)
    } else {
        engine_core::dav_href::DavHref::member(raw, &cx)
    }
    .expect("a readable href")
}

/// `xml` parsed, its hrefs read as an adapter with no home reads them.
pub(crate) fn located(xml: &str) -> crate::dav::MultiStatus {
    crate::dav::parse_multistatus(xml)
        .expect("a multistatus")
        .located(&crate::target::HrefReader::new(
            String::new(),
            engine_core::dav_href::HrefContext::unbound(),
        ))
}

/// A horizon no calendar here falls outside.
pub(crate) fn whole() -> engine_core::time::Horizon {
    engine_core::time::Horizon::new(
        "2000-01-01T00:00:00Z".parse().unwrap(),
        "2100-01-01T00:00:00Z".parse().unwrap(),
    )
    .unwrap()
}
