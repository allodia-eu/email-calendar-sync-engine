//! A test-only HTTP/1.1 proxy in front of a harness server: it can answer a request itself
//! (`intercept`) or rewrite the server's answer (`rewrite`), and records every request it saw.
//!
//! It speaks `Connection: close` to the client and HTTP/1.0 to the server, so a response is read
//! to its end and never chunked. Nothing is left running: dropping the [`Proxy`] stops its
//! accept thread.

use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

/// What the client asked.
#[derive(Debug, Clone)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub body: String,
    head: Vec<(String, String)>,
}

/// What the server answered, or the proxy makes up.
#[derive(Debug, Clone)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn status(status: u16) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }
}

type Intercept = dyn Fn(&Request) -> Option<Response> + Send + Sync;
type Rewrite = dyn Fn(&Request, Response) -> Response + Send + Sync;

/// What the proxy does to traffic.
pub struct Behaviour {
    pub intercept: Box<Intercept>,
    pub rewrite: Box<Rewrite>,
}

impl Behaviour {
    pub fn passthrough() -> Self {
        Self {
            intercept: Box::new(|_| None),
            rewrite: Box::new(|_, response| response),
        }
    }
}

/// A request the proxy saw and the status it answered.
#[derive(Debug, Clone)]
pub struct Seen {
    pub method: String,
    pub path: String,
    pub body: String,
    pub status: u16,
}

pub struct Proxy {
    /// `host:port` of the proxy.
    pub addr: String,
    pub seen: Arc<Mutex<Vec<Seen>>>,
    stop: Arc<AtomicBool>,
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// Starts a proxy to `upstream` (`host:port`).
pub fn start(upstream: &str, behaviour: Behaviour) -> Proxy {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind the proxy");
    listener.set_nonblocking(true).expect("non-blocking");
    let addr = listener.local_addr().expect("address").to_string();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let behaviour = Arc::new(behaviour);
    let (upstream, own) = (upstream.to_owned(), addr.clone());
    let (log, halt) = (seen.clone(), stop.clone());
    thread::spawn(move || {
        while !halt.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let (upstream, own) = (upstream.clone(), own.clone());
                    let (behaviour, log) = (behaviour.clone(), log.clone());
                    thread::spawn(move || serve(stream, &upstream, &own, &behaviour, &log));
                }
                Err(_) => thread::sleep(Duration::from_millis(10)),
            }
        }
    });
    Proxy { addr, seen, stop }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Reads one head (up to the blank line) and the body its `Content-Length` names.
type Head = (String, Vec<(String, String)>, Vec<u8>);

fn read_message(stream: &mut TcpStream) -> Option<Head> {
    let mut data = Vec::new();
    let mut chunk = [0_u8; 8192];
    let end = loop {
        if let Some(at) = find(&data, b"\r\n\r\n") {
            break at;
        }
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        data.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&data[..end]).into_owned();
    let mut lines = head.split("\r\n");
    let first = lines.next()?.to_owned();
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_owned(), value.trim().to_owned()))
        .collect();
    let length = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = data[end + 4..].to_vec();
    while body.len() < length {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    Some((first, headers, body))
}

fn serve(
    mut client: TcpStream,
    upstream: &str,
    own: &str,
    behaviour: &Behaviour,
    log: &Mutex<Vec<Seen>>,
) {
    let Some((first, head, body)) = read_message(&mut client) else {
        return;
    };
    let mut parts = first.split(' ');
    let (method, path) = (
        parts.next().unwrap_or_default().to_owned(),
        parts.next().unwrap_or_default().to_owned(),
    );
    let request = Request {
        method,
        path,
        body: String::from_utf8_lossy(&body).into_owned(),
        head,
    };
    let response = (behaviour.intercept)(&request).unwrap_or_else(|| {
        let forwarded = forward(&request, &body, upstream);
        (behaviour.rewrite)(&request, forwarded)
    });
    log.lock().expect("log").push(Seen {
        method: request.method.clone(),
        path: request.path.clone(),
        body: request.body.clone(),
        status: response.status,
    });
    let mut out = format!("HTTP/1.1 {} X\r\n", response.status).into_bytes();
    for (name, value) in &response.headers {
        let lower = name.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "content-length" | "transfer-encoding" | "connection"
        ) {
            continue;
        }
        let value = value.replace(&format!("http://{upstream}"), &format!("http://{own}"));
        out.extend_from_slice(format!("{name}: {value}\r\n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "Content-Length: {}\r\nConnection: close\r\n\r\n",
            response.body.len()
        )
        .as_bytes(),
    );
    out.extend_from_slice(&response.body);
    let _ = client.write_all(&out);
}

fn forward(request: &Request, body: &[u8], upstream: &str) -> Response {
    let mut server = TcpStream::connect(upstream).expect("connect upstream");
    let mut out = format!(
        "{} {} HTTP/1.0\r\nHost: {upstream}\r\n",
        request.method, request.path
    )
    .into_bytes();
    for (name, value) in &request.head {
        let lower = name.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "host" | "connection" | "content-length" | "transfer-encoding"
        ) {
            continue;
        }
        out.extend_from_slice(format!("{name}: {value}\r\n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "Content-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .as_bytes(),
    );
    out.extend_from_slice(body);
    server.write_all(&out).expect("send upstream");
    let mut data = Vec::new();
    server.read_to_end(&mut data).expect("read upstream");
    let end = find(&data, b"\r\n\r\n").expect("a response head");
    let head = String::from_utf8_lossy(&data[..end]).into_owned();
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .and_then(|code| code.parse().ok())
        .expect("a status");
    let headers = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_owned(), value.trim().to_owned()))
        .collect();
    Response {
        status,
        headers,
        body: data[end + 4..].to_vec(),
    }
}

/// `body` without the element `tag` (a local name, any prefix) and its content.
pub fn strip_element(body: &[u8], tag: &str) -> Vec<u8> {
    let text = String::from_utf8_lossy(body).into_owned();
    let mut out = String::new();
    let mut rest = text.as_str();
    let open = format!("{tag}>");
    while let Some(at) = rest.find(&open) {
        let Some(lt) = rest[..at].rfind('<') else {
            break;
        };
        let prefix = &rest[lt + 1..at];
        if prefix.starts_with('/') || prefix.contains('>') {
            out.push_str(&rest[..at + open.len()]);
            rest = &rest[at + open.len()..];
            continue;
        }
        let close = format!("</{prefix}{tag}>");
        let Some(end) = rest[at..].find(&close) else {
            break;
        };
        out.push_str(&rest[..lt]);
        rest = &rest[at + end + close.len()..];
    }
    out.push_str(rest);
    out.into_bytes()
}
