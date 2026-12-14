//! Microsoft Graph protocol errors and their classification into the engine
//! taxonomy.
//!
//! [`GraphError`] is the rich protocol-level error. At the provider-trait boundary
//! it converts into an [`engine_provider::ProviderError`] carrying an
//! engine-neutral [`FailureClass`], so callers branch on the class and never on
//! Graph specifics (`providers.md`). Graph error bodies are a documented
//! `{ "error": { "code", "message" } }` envelope; the `code` is captured for
//! diagnostics, and the HTTP status drives classification — including `410 Gone`
//! for an expired/invalid delta token, the analogue of JMAP
//! `cannotCalculateChanges`, which forces a full resync.
//!
//! The HTTP transport and its `reqwest`-error classification land with the
//! transport layer; this module covers the protocol/status surface that the pure
//! normalizers and (next) the fetch layer produce.

use engine_core::error::FailureClass;
use engine_provider::{CauseCode, FailureCause, ProviderError, ServerText};
use serde_json::Value;

/// A Microsoft Graph protocol failure.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum GraphError {
    /// The HTTP exchange itself failed (connect, TLS, a body, or a server that went quiet
    /// for longer than the shared deadlines allow).
    #[error("Graph transport error: {0}")]
    Transport(#[from] engine_http::SendError),

    /// The server returned a non-success HTTP status. The Graph error `code` is
    /// captured when the body carried the standard envelope and the code is of a code's shape
    /// ([`CauseCode`]). The body is kept, but shown nowhere ([`ServerText`]): it can echo what
    /// the request carried.
    #[error("Graph HTTP {status}{}", code_suffix(code.as_deref()))]
    Status {
        /// The HTTP status code.
        status: u16,
        /// The Graph error `code`, when the body carried the standard envelope and it is of a
        /// code's shape.
        code: Option<String>,
        /// The response body, possibly echoing what the request carried.
        body: ServerText,
        /// When the server said to come back — Graph's `Retry-After`, read off the reply
        /// by [`engine_http::Sent::stated_wait`]. Graph is the one adapter here whose server
        /// reliably names an instant, and until now the funnel read it for its own backoff
        /// and nothing above the transport ever saw it.
        retry_after: Option<core::time::Duration>,
    },

    /// A response was not the JSON the protocol requires.
    #[error("malformed Graph JSON: {0}")]
    Json(engine_provider::JsonFault),

    /// A response was structurally not what the protocol requires (a missing `id`,
    /// an absent `value` array or `@odata.deltaLink`, …).
    #[error("malformed Graph response: {0}")]
    Protocol(String),

    /// A mailbox address that cannot be put in a Graph URL path, refused before any
    /// request (`crate::principal`). The reason names what was wrong and never repeats the
    /// input.
    #[error("invalid mailbox address: {0}")]
    InvalidAddress(String),

    /// The credential could not be presented, or not replaced: the account's
    /// [`CredentialSource`](engine_provider::CredentialSource) did not permit the origin, had no
    /// credential to give, or did not answer within the request's deadline; the engine refused
    /// the origin (plaintext HTTP, except to loopback from an account configured there); or the
    /// credential is not a token, which is all Graph signs in with. In each of those nothing was
    /// sent. When the source fails as it is asked to replace a token Graph refused with a `401`,
    /// a request was sent and refused, and this takes the `401`'s place. Classified as the
    /// source classified it, and `Permanent` for a refusal.
    /// As a [`ProviderError`] it is the source's own, which says that no credential could be had
    /// ([`ProviderError::is_credential_failure`]).
    #[error("no credential to present: {0}")]
    Credential(ProviderError),
}

impl GraphError {
    /// Builds a [`GraphError::Status`], extracting the Graph error `code` from the
    /// standard `{ "error": { "code", "message" } }` body when present.
    #[must_use]
    pub fn status(status: u16, body: impl Into<String>) -> Self {
        let body = body.into();
        let code = error_code(&body);
        Self::Status {
            status,
            code,
            body: ServerText::from(body),
            retry_after: None,
        }
    }

    /// What the server answered, as a status and a code and nothing it wrote in prose; `None`
    /// where no answer is behind the error. The one reading of a Graph refusal for a host.
    #[must_use]
    pub fn cause(&self) -> Option<FailureCause> {
        match self {
            Self::Status { status, code, .. } => {
                let cause = FailureCause::http(*status);
                Some(
                    code.as_deref()
                        .map_or(cause.clone(), |code| cause.with_code(code)),
                )
            }
            Self::Credential(source) => source.cause().cloned(),
            _ => None,
        }
    }

    /// `error` with this error as its source and what the server answered as its cause: the one
    /// way an adapter turns a Graph error into the engine's.
    pub(crate) fn carrying(self, error: ProviderError) -> ProviderError {
        error.with_cause(self.cause()).with_source(self)
    }

    /// Records when the server said this would clear, from [`engine_http::Sent::stated_wait`].
    #[must_use]
    pub fn with_retry_after(mut self, wait: Option<core::time::Duration>) -> Self {
        if let Self::Status { retry_after, .. } = &mut self {
            *retry_after = wait;
        }
        self
    }

    /// When the server said to come back, if it said.
    #[must_use]
    pub fn retry_after(&self) -> Option<core::time::Duration> {
        match self {
            Self::Status { retry_after, .. } => *retry_after,
            _ => None,
        }
    }

    /// Builds a [`GraphError::Protocol`].
    #[must_use]
    pub fn protocol(detail: impl Into<String>) -> Self {
        Self::Protocol(detail.into())
    }

    /// What this error is as the failure of a submission: the class it always has, except
    /// where the request may have reached the server and no answer of its own came back
    /// ([`leaves_outcome_unknown`](Self::leaves_outcome_unknown)). That one may have sent the
    /// message, so it needs confirming and is never retried
    /// (`ProviderError::needs_confirmation`).
    pub(crate) fn into_submission_error(self) -> ProviderError {
        self.unless_unknown("the message may have been sent")
    }

    /// What this error is as the failure of a calendar or contact write: the class it always
    /// has, which means the write was not applied, except where it may have been
    /// ([`leaves_outcome_unknown`](Self::leaves_outcome_unknown)).
    pub(crate) fn into_write_error(self) -> ProviderError {
        self.unless_unknown("the change may have been applied")
    }

    /// Whether this error, ending a request that changes something, leaves unknown whether it
    /// did: the exchange failed after the request may have reached the server, a gateway's
    /// `502` or `504` says the server behind it gave no answer rather than that it refused,
    /// or a success arrived whose body cannot be read. Every other status is the server's own
    /// answer, and a connect or handshake that never completed sent nothing.
    pub(crate) fn leaves_outcome_unknown(&self) -> bool {
        match self {
            Self::Transport(err) => err.may_have_been_received(),
            Self::Status { status, .. } => engine_http::gateway_without_answer(*status),
            Self::Json(_) => true,
            // Nothing was sent, or what was sent was refused with a `401`, which says the
            // request was not processed.
            Self::Protocol(_) | Self::InvalidAddress(_) | Self::Credential(_) => false,
        }
    }

    /// The body of a write's success, where the adapter needs nothing from it beyond the
    /// status: the body when it reads, and none when it is not JSON, because the status
    /// already says the write was done. Every failure is as
    /// [`into_write_error`](Self::into_write_error).
    pub(crate) fn optional_answer(
        result: Result<Option<Value>, Self>,
    ) -> Result<Option<Value>, ProviderError> {
        match result {
            // The transport makes this only from a success's body.
            Err(Self::Json(_)) => Ok(None),
            other => other.map_err(Self::into_write_error),
        }
    }

    fn unless_unknown(self, outcome: &str) -> ProviderError {
        if self.leaves_outcome_unknown() {
            let detail = format!("{self}; {outcome}");
            self.carrying(ProviderError::needs_confirmation(detail))
        } else {
            self.into()
        }
    }

    /// Whether this is Exchange answering for a message it has not converted to MIME. Some
    /// convert on a later request; one that does not (a meeting message whose MIME and
    /// iCalendar methods disagree is one) answers the same every time, which only the host's
    /// own count of attempts can tell apart.
    fn is_unconvertible_message(&self) -> bool {
        matches!(
            self,
            Self::Status { status: 500, code: Some(code), .. }
                if code == "ErrorMimeContentConversionFailed"
        )
    }

    /// The engine-neutral class this protocol error maps to.
    #[must_use]
    pub fn failure_class(&self) -> FailureClass {
        match self {
            Self::Transport(e) => transport_class(e),
            Self::Status { status, .. } => status_class(*status),
            // Malformed JSON or a structurally invalid response is a protocol-level
            // incompatibility, and a malformed address is the caller's input: retrying the
            // same request will not fix either.
            Self::Json(_) | Self::Protocol(_) | Self::InvalidAddress(_) => FailureClass::Permanent,
            // The source's own class: a broker that is down is retried, consent that is gone is
            // the person's to give again.
            Self::Credential(source) => source.class(),
        }
    }
}

/// Maps a failed exchange to a [`FailureClass`]: a body that did not decode is a permanent
/// protocol mismatch; every other failure, a server gone quiet included, is transient.
fn transport_class(err: &engine_http::SendError) -> FailureClass {
    if err.is_decode() {
        FailureClass::Permanent
    } else {
        FailureClass::Retryable
    }
}

/// A client error outside any exchange, such as a client that could not be built.
/// A response that is not the JSON a read needs, without what it held.
impl From<serde_json::Error> for GraphError {
    fn from(err: serde_json::Error) -> Self {
        Self::Json(err.into())
    }
}

impl From<reqwest::Error> for GraphError {
    fn from(err: reqwest::Error) -> Self {
        Self::Transport(err.into())
    }
}

/// The source's failure, or the engine's refusal of an origin or a kind of credential, with
/// the class it gave.
impl From<engine_provider::CredentialFailure> for GraphError {
    fn from(failure: engine_provider::CredentialFailure) -> Self {
        Self::Credential(failure.into_error())
    }
}

/// ` (code X)` where the error names a code, else nothing.
fn code_suffix(code: Option<&str>) -> String {
    code.map(|code| format!(" (code {code})"))
        .unwrap_or_default()
}

/// Extracts the Graph error `code` from a `{ "error": { "code": .. } }` body, or `None` when the
/// body is not the standard envelope or the code is not of a code's shape ([`CauseCode`]).
fn error_code(body: &str) -> Option<String> {
    let value: Value = serde_json::from_str(body).ok()?;
    let code = value.get("error")?.get("code")?.as_str()?;
    CauseCode::new(code).map(|code| code.as_str().to_owned())
}

/// Maps an HTTP status to a [`FailureClass`]. Graph throttles with `429`
/// (+ `Retry-After`); an expired/invalid delta token is `410 Gone`, which forces a
/// full resync (the analogue of JMAP `cannotCalculateChanges`); a failed write
/// precondition — a stale `If-Match` ETag on a calendar write — is `409`/`412`, a
/// [`Conflict`](FailureClass::Conflict) the caller resolves by refetch-and-retry.
fn status_class(status: u16) -> FailureClass {
    match status {
        401 => FailureClass::Authentication,
        409 | 412 => FailureClass::Conflict,
        410 => FailureClass::NeedsResync,
        429 => FailureClass::RateLimited,
        500..=599 => FailureClass::Retryable,
        _ => FailureClass::Permanent,
    }
}

/// A calendar or contact write the server said it performed, in an answer that does not say
/// what it performed: a success with no body, or one missing the identity the caller needs.
/// The write may have been applied, so it needs confirming
/// (`ProviderError::needs_confirmation`).
pub(crate) fn unread_answer(detail: &str) -> ProviderError {
    ProviderError::needs_confirmation(format!("{detail}; the change may have been applied"))
}

impl From<GraphError> for ProviderError {
    fn from(err: GraphError) -> Self {
        // The source's own error, passed through as it gave it: its class, and a rate limit's
        // instant with it.
        if let GraphError::Credential(source) = err {
            return source;
        }
        let class = err.failure_class();
        let detail = err.to_string();
        // A rate limit is the one class that carries *when*: the outbox obeys a provider's
        // instant outright, past its own derived cap, and a host schedules from it.
        let error = if class == FailureClass::RateLimited {
            ProviderError::rate_limited(detail, err.retry_after().map(Into::into))
        } else if err.is_unconvertible_message() {
            ProviderError::unconvertible_source(detail)
        } else {
            ProviderError::new(class, detail)
        };
        err.carrying(error)
    }
}

#[cfg(test)]
#[path = "error_cause_tests.rs"]
mod cause_tests;

#[cfg(test)]
mod tests {
    use super::*;

    /// Graph is the one server here that reliably names an instant, in a `Retry-After`
    /// header on its `429` — and until #218's follow-up the send funnel read that header
    /// for its own backoff and then discarded it, so nothing above the transport ever
    /// learned it. A window-scale wait is exactly the case: the funnel declines to sleep
    /// on it, and the number is the only thing that makes the refusal actionable.
    #[test]
    fn a_retry_after_graph_sent_reaches_the_neutral_error() {
        use engine_provider::ProviderError;

        let throttled = GraphError::status(429, r#"{"error":{"code":"ApplicationThrottled"}}"#)
            .with_retry_after(Some(core::time::Duration::from_mins(5)));
        let neutral: ProviderError = throttled.into();
        assert_eq!(neutral.class(), FailureClass::RateLimited);
        assert_eq!(
            neutral
                .retry_after()
                .map(engine_core::time::Duration::seconds),
            Some(300),
        );
    }

    #[test]
    fn a_status_that_is_not_a_throttle_carries_no_instant() {
        use engine_provider::ProviderError;

        // The guard that keeps the number meaningful: it is only ever read beside
        // `RateLimited`, so it must not ride out on any other class.
        let gone = GraphError::status(404, r#"{"error":{"code":"ErrorItemNotFound"}}"#)
            .with_retry_after(Some(core::time::Duration::from_mins(5)));
        let neutral: ProviderError = gone.into();
        assert_ne!(neutral.class(), FailureClass::RateLimited);
        assert_eq!(neutral.retry_after(), None);
    }

    const BAD_REQUEST: &str = include_str!("../tests/fixtures/error/bad_request.json");
    const UNAUTHORIZED: &str = include_str!("../tests/fixtures/error/unauthorized.json");
    const MIME_CONVERSION_FAILED: &str =
        include_str!("../tests/fixtures/error/mime_content_conversion_failed.json");

    #[test]
    fn only_a_message_exchange_cannot_convert_is_an_unconvertible_source() {
        use engine_provider::ProviderError;

        let unconvertible: ProviderError = GraphError::status(500, MIME_CONVERSION_FAILED).into();
        assert!(unconvertible.is_unconvertible_source());
        // Exchange answers the same for a message it has not converted yet, so it is not
        // given up on.
        assert!(!unconvertible.is_item_unavailable());
        // Account-wide refusals are permanent too, but say nothing about one message.
        for other in [
            GraphError::status(403, r#"{"error":{"code":"ErrorAccessDenied"}}"#),
            GraphError::status(500, r#"{"error":{"code":"generalException"}}"#),
            GraphError::Protocol("missing id".into()),
        ] {
            let neutral: ProviderError = other.into();
            assert!(!neutral.is_item_unavailable(), "{neutral}");
            assert!(!neutral.is_unconvertible_source(), "{neutral}");
        }
    }

    #[test]
    fn a_message_exchange_cannot_convert_to_mime_is_retried_like_other_500s() {
        // Captured from `$value`. Some messages answer it once and succeed minutes later, so it
        // is retried; one that never converts is the host's to give up on after its own count.
        let unconvertible = GraphError::status(500, MIME_CONVERSION_FAILED);
        assert_eq!(unconvertible.failure_class(), FailureClass::Retryable);
        let other = GraphError::status(500, r#"{"error":{"code":"generalException"}}"#);
        assert_eq!(other.failure_class(), FailureClass::Retryable);
    }

    #[test]
    fn real_error_bodies_yield_their_code_and_class() {
        // The captured 400 and 401 envelopes carry their documented codes.
        let bad = GraphError::status(400, BAD_REQUEST);
        assert!(matches!(&bad, GraphError::Status { code: Some(c), .. } if c == "BadRequest"));
        assert_eq!(bad.failure_class(), FailureClass::Permanent);

        let unauth = GraphError::status(401, UNAUTHORIZED);
        assert!(
            matches!(&unauth, GraphError::Status { code: Some(c), .. } if c == "InvalidAuthenticationToken")
        );
        assert_eq!(unauth.failure_class(), FailureClass::Authentication);
        // Display carries the status, code, and body.
        assert!(unauth.to_string().contains("401"));
        assert!(unauth.to_string().contains("InvalidAuthenticationToken"));
    }

    #[test]
    fn status_codes_map_to_engine_classes() {
        // 410 Gone (expired delta token) forces a resync; 429 throttles; 5xx retries.
        assert_eq!(
            GraphError::status(410, "{}").failure_class(),
            FailureClass::NeedsResync
        );
        assert_eq!(
            GraphError::status(429, "{}").failure_class(),
            FailureClass::RateLimited
        );
        assert_eq!(
            GraphError::status(503, "{}").failure_class(),
            FailureClass::Retryable
        );
        assert_eq!(
            GraphError::status(404, "{}").failure_class(),
            FailureClass::Permanent
        );
        // A stale If-Match on a calendar write is a conflict (refetch, then retry).
        assert_eq!(
            GraphError::status(412, "{}").failure_class(),
            FailureClass::Conflict
        );
        assert_eq!(
            GraphError::status(409, "{}").failure_class(),
            FailureClass::Conflict
        );
    }

    #[test]
    fn a_body_without_the_envelope_has_no_code() {
        // A non-JSON body and a JSON body without an `error.code` both yield None.
        assert!(matches!(
            GraphError::status(400, "not json at all"),
            GraphError::Status { code: None, .. }
        ));
        assert!(matches!(
            GraphError::status(500, r#"{"unexpected":true}"#),
            GraphError::Status { code: None, .. }
        ));
    }

    #[test]
    fn protocol_and_json_errors_are_permanent() {
        let protocol = GraphError::protocol("response had no value array");
        assert_eq!(protocol.failure_class(), FailureClass::Permanent);
        assert!(protocol.to_string().contains("no value array"));

        let json: GraphError = serde_json::from_str::<Value>("{ not json")
            .unwrap_err()
            .into();
        assert_eq!(json.failure_class(), FailureClass::Permanent);
        assert!(json.to_string().contains("malformed Graph JSON"));
    }

    #[test]
    fn a_credential_failure_keeps_the_class_its_source_gave() {
        // A broker that is down is retried; nothing was sent, so a submission it stopped is
        // not left needing confirmation.
        let failure = GraphError::Credential(ProviderError::retryable("the broker is down"));
        assert_eq!(failure.failure_class(), FailureClass::Retryable);
        assert!(!failure.leaves_outcome_unknown());
        let neutral = failure.into_submission_error();
        assert_eq!(neutral.class(), FailureClass::Retryable);
        assert_eq!(
            neutral.detail(),
            "the broker is down",
            "passed through as it came"
        );
    }

    #[test]
    fn converts_into_classified_provider_error_with_source() {
        let provider: ProviderError = GraphError::status(401, UNAUTHORIZED).into();
        assert_eq!(provider.class(), FailureClass::Authentication);
        // The original Graph error stays reachable through the source chain.
        assert!(std::error::Error::source(&provider).is_some());
    }
}
