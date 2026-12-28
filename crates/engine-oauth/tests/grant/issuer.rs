//! An issuer on loopback that treats a repeated refresh token as told, and fails as told.

use std::{
    collections::VecDeque,
    io::Write,
    net::TcpListener,
    sync::{Arc, Condvar, Mutex},
};

use engine_http::test_server::{read_request_blocking, reply};
use engine_oauth::TokenEndpoint;
use tokio::sync::watch;

use crate::support::{LIFE, TestClock};

/// What an issuer does with a refresh token it has replaced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reuse {
    /// It never replaces one.
    NeverReplaced,
    /// For a minute it gives the same successor again.
    SameSuccessor,
    /// For half a minute it gives a new one.
    NewSuccessor,
    /// It refuses.
    Refuses,
    /// It refuses, and ends the grant.
    Revokes,
}

/// What happens to the next request in place of a plain answer.
#[derive(Debug, Clone)]
pub(crate) enum Fault {
    /// It never arrives.
    Lost,
    /// It is processed, and the answer never comes.
    AnswerLost,
    /// It is processed, and the answer is a page of something else.
    Unreadable,
    /// It is processed, and the answer breaks off after the refresh token.
    Cut,
    /// It is not processed; this is answered: a status, more header lines, and a body.
    Says(&'static str, &'static str, &'static str),
}

/// The issuer's refusal of a grant.
pub(crate) const REFUSAL: Fault = Fault::Says(
    "400 Bad Request",
    "",
    r#"{"error":"invalid_grant","error_description":"no such token"}"#,
);

#[derive(Debug)]
struct Books {
    reuse: Reuse,
    /// The refresh tokens that are good, by number.
    live: Vec<u32>,
    replaced: Option<(u32, u64)>,
    issued: u32,
    faults: VecDeque<Fault>,
    /// The refresh token each request presented.
    presented: Vec<String>,
    /// Bytes received on any connection.
    bytes: usize,
}

/// An issuer of refresh tokens `rt-1`, `rt-2`, … and access tokens `at-2`, …
#[derive(Debug, Clone)]
pub(crate) struct Issuer {
    base: String,
    books: Arc<Mutex<Books>>,
    clock: Arc<TestClock>,
    /// Requests from this one on are read and not answered.
    held: Arc<(Mutex<usize>, Condvar)>,
    received: watch::Receiver<usize>,
}

impl Issuer {
    pub(crate) fn new(reuse: Reuse, clock: &Arc<TestClock>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("address"));
        let (count, received) = watch::channel(0);
        let issuer = Self {
            base,
            books: Arc::new(Mutex::new(Books {
                reuse,
                live: vec![1],
                replaced: None,
                issued: 1,
                faults: VecDeque::new(),
                presented: Vec::new(),
                bytes: 0,
            })),
            clock: Arc::clone(clock),
            held: Arc::new((Mutex::new(usize::MAX), Condvar::new())),
            received,
        };
        let own = issuer.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let request = read_request_blocking(&mut stream);
                own.books.lock().unwrap().bytes += request.len();
                // A connection that came up and was never written to.
                if request.is_empty() {
                    continue;
                }
                let answer = own.answer(&String::from_utf8_lossy(&request));
                count.send_modify(|count| *count += 1);
                own.wait_while_held(*own.received.borrow());
                let answer = answer.replacen("\r\n", "\r\nConnection: close\r\n", 1);
                let _ = stream.write_all(answer.as_bytes());
            }
        });
        issuer
    }

    pub(crate) fn endpoint(&self) -> TokenEndpoint {
        TokenEndpoint::new(&self.url(), "client-1").expect("an endpoint")
    }

    /// The URL of its [`endpoint`](Self::endpoint).
    pub(crate) fn url(&self) -> String {
        format!("{}/token", self.base)
    }

    /// Puts `faults` before the next requests.
    pub(crate) fn next(&self, faults: impl IntoIterator<Item = Fault>) {
        self.books.lock().unwrap().faults.extend(faults);
    }

    /// The refresh tokens presented so far.
    pub(crate) fn presented(&self) -> Vec<String> {
        self.books.lock().unwrap().presented.clone()
    }

    /// How many bytes of any request ever arrived.
    pub(crate) fn bytes(&self) -> usize {
        self.books.lock().unwrap().bytes
    }

    pub(crate) fn requests(&self) -> usize {
        self.presented().len()
    }

    /// Reads requests from now on and answers none until [`release`](Self::release).
    pub(crate) fn hold(&self) {
        self.hold_from(1);
    }

    /// As [`hold`](Self::hold), once the requests before the one numbered `first` are answered.
    pub(crate) fn hold_from(&self, first: usize) {
        *self.held.0.lock().unwrap() = first;
    }

    /// A copy of a request made with `token` arrives late. Nobody waits for its answer, and it is
    /// not counted as presented.
    #[cfg(unix)]
    pub(crate) fn a_copy_arrives(&self, token: &str) {
        let now = self.clock.unix();
        let _ = self.books.lock().unwrap().redeem(token, now);
    }

    pub(crate) fn release(&self) {
        *self.held.0.lock().unwrap() = usize::MAX;
        self.held.1.notify_all();
    }

    pub(crate) async fn has_received(&self, count: usize) {
        let mut received = self.received.clone();
        received.wait_for(|seen| *seen >= count).await.unwrap();
    }

    fn wait_while_held(&self, number: usize) {
        let held = self.held.0.lock().unwrap();
        drop(
            self.held
                .1
                .wait_while(held, |first| *first <= number)
                .unwrap(),
        );
    }

    /// The answer to `request`; empty closes the connection.
    fn answer(&self, request: &str) -> String {
        let body = request.split("\r\n\r\n").nth(1).unwrap_or_default();
        let token = url::form_urlencoded::parse(body.as_bytes())
            .find(|(name, _)| name == "refresh_token")
            .map(|(_, value)| value.into_owned())
            .unwrap_or_default();
        let mut books = self.books.lock().unwrap();
        books.presented.push(token.clone());
        let fault = books.faults.pop_front();
        match fault {
            Some(Fault::Lost) => return String::new(),
            Some(Fault::Says(status, headers, body)) => {
                return reply(status, "application/json", body).replacen(
                    "\r\n",
                    &format!("\r\n{headers}"),
                    1,
                );
            }
            _ => {}
        }
        let answer = books.redeem(&token, self.clock.unix());
        match (fault, answer) {
            (Some(Fault::AnswerLost), _) => String::new(),
            (Some(Fault::Unreadable), _) => reply("200 OK", "text/html", "<p>Sign in to Wi-Fi"),
            (Some(Fault::Cut), Some(number)) => reply(
                "200 OK",
                "application/json",
                &format!(r#"{{"refresh_token":"rt-{number}","access_tok"#),
            ),
            (_, Some(number)) => reply(
                "200 OK",
                "application/json",
                &format!(
                    r#"{{"access_token":"at-{}","refresh_token":"rt-{number}","expires_in":{LIFE}}}"#,
                    books.presented.len() + 1
                ),
            ),
            (_, None) => reply(
                "400 Bad Request",
                "application/json",
                r#"{"error":"invalid_grant"}"#,
            ),
        }
    }
}

impl Books {
    /// The number of the refresh token that `token` brings, or `None` for a refusal.
    fn redeem(&mut self, token: &str, now: u64) -> Option<u32> {
        let number = token.strip_prefix("rt-")?.parse().ok()?;
        if self.live.contains(&number) {
            if self.reuse == Reuse::NeverReplaced {
                return Some(number);
            }
            self.live.retain(|live| *live != number);
            self.replaced = Some((number, now));
            return Some(self.issue());
        }
        let ago = self
            .replaced
            .filter(|(replaced, _)| *replaced == number)
            .map(|(_, at)| now.saturating_sub(at));
        match (self.reuse, ago) {
            (Reuse::SameSuccessor, Some(..=60)) => self.live.last().copied(),
            (Reuse::NewSuccessor, Some(..=30)) => Some(self.issue()),
            (Reuse::Revokes, _) => {
                self.live.clear();
                None
            }
            _ => None,
        }
    }

    fn issue(&mut self) -> u32 {
        self.issued += 1;
        self.live.push(self.issued);
        self.issued
    }
}
