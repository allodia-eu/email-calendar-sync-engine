//! Why an exchange with a server failed, and whether the request may have reached it.

use core::time::Duration;

/// A failed exchange: the HTTP client's own error, or a server that went quiet for longer
/// than its [`Deadlines`](engine_provider::Deadlines) allow.
///
/// It also says whether the request **may have been received**, which is the one thing an
/// adapter needs beyond the cause. An idempotent request is retryable either way. A
/// submission is retryable only when the server cannot have had all of it: a failed connect
/// or handshake, a body the server stopped taking before its end, or an answer it gave before
/// it had the whole request. A server that refused the request did not act on it either, even
/// where the refusal's own body was cut short. Anything else leaves it open whether the server
/// acted, so a submission is a question for the user, never a retry.
///
/// Where the client cannot say how far a request got, this answers that it may have been
/// received. That is the answer that never sends a message twice.
#[derive(Debug)]
pub struct SendError {
    cause: Cause,
    reached: Reached,
}

#[derive(Debug)]
enum Cause {
    /// The HTTP client failed: a refused or reset connection, a TLS failure, a body that did
    /// not decode, or the dial bound the shared client carries.
    Http(reqwest::Error),
    /// The connection broke while a reply's body was being read. The client reports it as a
    /// body that did not decode, which it is not: the same request may well be answered whole.
    Body(reqwest::Error),
    /// The server answered with this status before it had the whole request, and the status
    /// does not say that it refused it.
    Early(u16),
    /// The server sent or took nothing for `waited`. `what` names what did not happen.
    Silent {
        what: &'static str,
        waited: Duration,
    },
    /// A submission's hand-over could not be recorded, so the end of the request was never
    /// sent. The detail says why.
    Withheld(String),
}

/// How far the request got before the exchange failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reached {
    /// The server cannot have had the whole request.
    NotWhole,
    /// The server had the request, and refused it.
    Refused,
    /// The server may have had the whole request.
    Possibly,
}

impl SendError {
    /// A failure the HTTP client reported for a request that `reached` as far as stated.
    ///
    /// A connect failure, the dial bound included, is never past the server, whatever the
    /// caller believed about the body.
    pub(crate) fn http(err: reqwest::Error, reached: Reached) -> Self {
        let reached = if err.is_connect() || err.is_builder() {
            Reached::NotWhole
        } else {
            reached
        };
        Self {
            // The request's address names what it is about, and the client's error repeats it.
            cause: Cause::Http(err.without_url()),
            reached,
        }
    }

    /// A reply whose body could not be read to its end. `status` is the reply's own: a refusal
    /// is one however little of its body arrived.
    pub(crate) fn body(err: reqwest::Error, status: u16) -> Self {
        Self {
            cause: Cause::Body(err.without_url()),
            reached: Reached::Possibly,
        }
        .answered(status)
    }

    /// This failure to read a body, as what a reply with `status` leaves open.
    fn answered(mut self, status: u16) -> Self {
        if status >= 400 && !may_follow_acceptance(status) {
            self.reached = Reached::Refused;
        }
        self
    }

    /// A reply with `status`, given before the server had the whole request.
    pub(crate) fn early(status: u16) -> Self {
        Self {
            cause: Cause::Early(status),
            reached: Reached::NotWhole,
        }
    }

    /// A server that sent or took nothing for `waited`.
    pub(crate) fn silent(what: &'static str, waited: Duration, reached: Reached) -> Self {
        Self {
            cause: Cause::Silent { what, waited },
            reached,
        }
    }

    /// A server that sent nothing of a reply's body for `waited`; `status` is the reply's own.
    pub(crate) fn silent_body(waited: Duration, status: u16) -> Self {
        Self::silent("the server sent nothing", waited, Reached::Possibly).answered(status)
    }

    /// A submission whose hand-over could not be recorded, abandoned before its end: never
    /// received, so a retry is safe. The funnel makes these; a test transport that commits
    /// the hand-over itself makes one when that fails, so its failure reads as the real one.
    #[must_use]
    pub fn withheld(detail: String) -> Self {
        Self {
            cause: Cause::Withheld(detail),
            reached: Reached::NotWhole,
        }
    }

    /// Whether the exchange ran out of time: a bound on a silent server, the shared client's
    /// dial bound, or any other timeout the HTTP client reports.
    #[must_use]
    pub fn is_timeout(&self) -> bool {
        match &self.cause {
            Cause::Http(err) | Cause::Body(err) => err.is_timeout(),
            Cause::Silent { .. } => true,
            Cause::Early(_) | Cause::Withheld(_) => false,
        }
    }

    /// Whether a body arrived and did not decode, which a retry of the same request will not
    /// change. A body that stopped short is not one.
    #[must_use]
    pub fn is_decode(&self) -> bool {
        matches!(&self.cause, Cause::Http(err) if err.is_decode())
    }

    /// Whether the server may have received the whole request, and so may have acted on it.
    ///
    /// `false` only when it cannot have: the connection or its TLS handshake never completed,
    /// the server stopped taking the request body before its end, it answered before it had all
    /// of it, or it refused the request in an answer whose body then broke off. An adapter reads
    /// this on a submission, where `true` means the message may have been accepted.
    #[must_use]
    pub fn may_have_been_received(&self) -> bool {
        self.reached == Reached::Possibly
    }
}

/// Whether `status` is a gateway saying the server behind it gave no answer: `502 Bad Gateway`
/// or `504 Gateway Timeout` (RFC 9110 §15.6.3, §15.6.5).
///
/// These two are not the only statuses that leave a write's outcome open:
/// [`may_follow_acceptance`] is the rule for that.
#[must_use]
pub fn gateway_without_answer(status: u16) -> bool {
    matches!(status, 502 | 504)
}

/// Whether a reply with `status` can follow a request the server carried out, although the
/// status does not say that it did. A request that must not be repeated is then neither done nor
/// refused: its outcome is unknown, unless the reply's body states a refusal in terms the
/// protocol defines.
///
/// - Any `5xx` (RFC 9110 §15.6): the server, or something in front of it, failed while it had the
///   request. Nothing says at which point.
/// - `408 Request Timeout` (§15.5.9): meant for a request that never arrived whole, and also what a
///   gateway gives when a connection it had already forwarded the request on stood idle.
/// - A `3xx` (§15.4), which nothing here follows: `303 See Other` is how a server points at the
///   result of a request it has carried out.
///
/// Every other `4xx` refuses the request, and a `2xx` performed it.
#[must_use]
pub fn may_follow_acceptance(status: u16) -> bool {
    matches!(status, 300..=399 | 408 | 500..=599)
}

impl core::fmt::Display for SendError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match &self.cause {
            Cause::Http(err) | Cause::Body(err) => {
                core::fmt::Display::fmt(err, f)?;
                // The client's own line names only the stage that failed ("error sending
                // request"); why it failed (a name that did not resolve, a refused connection, a
                // timeout) is in its sources, and is what tells a dead network from a slow server.
                let mut next = std::error::Error::source(err);
                while let Some(source) = next {
                    write!(f, ": {source}")?;
                    next = source.source();
                }
                Ok(())
            }
            Cause::Early(status) => write!(
                f,
                "the server answered {status} before it had the whole request"
            ),
            Cause::Silent { what, waited } => write!(f, "{what} for {}s", waited.as_secs()),
            Cause::Withheld(detail) => f.write_str(detail),
        }
    }
}

impl std::error::Error for SendError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.cause {
            Cause::Http(err) | Cause::Body(err) => Some(err),
            Cause::Early(_) | Cause::Silent { .. } | Cause::Withheld(_) => None,
        }
    }
}

/// A client error outside any exchange, such as a client that could not be built, or one
/// whose request is not known to have stopped short of the server.
impl From<reqwest::Error> for SendError {
    fn from(err: reqwest::Error) -> Self {
        Self::http(err, Reached::Possibly)
    }
}

#[cfg(test)]
mod tests {
    use core::{fmt::Write as _, time::Duration};

    use super::{Reached, SendError};

    #[test]
    fn a_silent_server_is_a_timeout_and_says_for_how_long() {
        let minute = Duration::from_mins(1);
        let err = SendError::silent("the server sent nothing", minute, Reached::Possibly);
        assert!(err.is_timeout());
        assert!(!err.is_decode());
        assert!(err.may_have_been_received());
        assert_eq!(err.to_string(), "the server sent nothing for 60s");
        assert!(std::error::Error::source(&err).is_none());
    }

    #[test]
    fn a_body_the_server_stopped_taking_was_not_received() {
        let minute = Duration::from_mins(1);
        let err = SendError::silent("the server took nothing", minute, Reached::NotWhole);
        assert!(!err.may_have_been_received());
    }

    #[tokio::test]
    async fn a_connect_failure_never_reached_the_server_whatever_the_caller_believed() {
        // Bound and released, so nothing listens on the port.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .expect("free port")
            .port();
        let refused = crate::client(
            &engine_tls::TlsClientConfig::bundled(),
            &crate::test_server::user_agent(),
        )
        .build()
        .expect("client")
        .get(format!("http://127.0.0.1:{port}/"))
        .send()
        .await
        .expect_err("nothing listens there");
        let err = SendError::http(refused, Reached::Possibly);
        assert!(!err.may_have_been_received(), "{err}");
        assert!(!err.is_timeout(), "{err}");
        assert!(std::error::Error::source(&err).is_some());
        // The line says why, not only that sending failed.
        assert!(err.to_string().to_lowercase().contains("refused"), "{err}");
    }

    /// A request's address names what it is about (a mailbox, an event's uid, a blob), and the
    /// client's own error repeats it, in its text and in its `Debug`. A failed exchange says
    /// that it failed and how, never where.
    #[tokio::test]
    async fn a_failed_exchange_does_not_name_the_address_it_was_for() {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .expect("free port")
            .port();
        let refused = crate::client(
            &engine_tls::TlsClientConfig::bundled(),
            &crate::test_server::user_agent(),
        )
        .build()
        .expect("client")
        .get(format!(
            "http://127.0.0.1:{port}/users/bob@example.com/events/SECRET-UID.ics?q=SECRET-QUERY"
        ))
        .send()
        .await
        .expect_err("nothing listens there");
        let err = SendError::http(refused, Reached::Possibly);
        let mut all = format!("{err} {err:?}");
        let mut next = std::error::Error::source(&err);
        while let Some(source) = next {
            let _ = write!(all, " {source} {source:?}");
            next = source.source();
        }
        for leak in ["SECRET", "bob@example.com", "/users/"] {
            assert!(!all.contains(leak), "{leak} in {all}");
        }
    }

    fn everything(err: &SendError) -> String {
        let mut all = format!("{err} {err:?}");
        let mut next = std::error::Error::source(err);
        while let Some(source) = next {
            let _ = write!(all, " {source} {source:?}");
            next = source.source();
        }
        all
    }

    fn client() -> reqwest::Client {
        crate::client(
            &engine_tls::TlsClientConfig::bundled(),
            &crate::test_server::user_agent(),
        )
        .build()
        .expect("client")
    }

    /// A name that does not resolve fails in the resolver, a different path from a refused
    /// connection, and its error names the host.
    #[tokio::test]
    async fn a_name_that_does_not_resolve_is_not_named_either() {
        let err = client()
            .get("http://secret-host-bob.invalid/users/bob@example.com/SECRET-UID.ics")
            .send()
            .await
            .expect_err("a name under .invalid never resolves");
        let all = everything(&SendError::http(err, Reached::Possibly));
        for leak in ["secret-host", "SECRET", "bob@example.com"] {
            assert!(!all.contains(leak), "{leak} in {all}");
        }
    }

    /// A redirect the server chose carries its `Location` into the client's error.
    #[tokio::test]
    async fn a_redirect_the_server_chose_is_not_named() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener");
        let port = listener.local_addr().expect("address").port();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut buffer = [0_u8; 1024];
                let _ = socket.read(&mut buffer).await;
                let reply = format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{port}/SECRET-LOC/bob@example.com\r\n\
                     Content-Length: 0\r\n\r\n"
                );
                let _ = socket.write_all(reply.as_bytes()).await;
            }
        });
        let err = client()
            .get(format!("http://127.0.0.1:{port}/start"))
            .send()
            .await
            .expect_err("a redirect loop ends");
        let all = everything(&SendError::http(err, Reached::Possibly));
        for leak in ["SECRET-LOC", "bob@example.com", "/start"] {
            assert!(!all.contains(leak), "{leak} in {all}");
        }
    }
}
