//! CalDAV/WebDAV protocol errors and their classification into the engine taxonomy.
//!
//! [`CalDavError`] is the rich protocol-level error (transport, HTTP status,
//! malformed WebDAV XML, malformed iCalendar, structural protocol violations). At
//! the provider-trait boundary it converts into an
//! [`engine_provider::ProviderError`] carrying an engine-neutral [`FailureClass`],
//! so callers branch on the class and never on CalDAV specifics (`providers.md`).
//! The status mapping follows the WebDAV/CalDAV RFCs (4918 §11, 4791, 6578 §3.2).

use engine_core::error::FailureClass;
use engine_provider::{ProviderError, ServerText};

/// A CalDAV protocol or transport failure.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum CalDavError {
    /// The HTTP exchange itself failed (connect, TLS, a body, or a server that went quiet
    /// for longer than the shared deadlines allow).
    #[error("CalDAV transport error: {0}")]
    Transport(#[from] engine_http::SendError),

    /// The server returned a non-success HTTP status. The body is kept, for detecting the
    /// RFC 6578 `valid-sync-token` precondition and the like, but shown nowhere
    /// ([`ServerText`]): it can echo what the request carried.
    #[error("CalDAV HTTP {status}")]
    Status {
        /// The HTTP status code.
        status: u16,
        /// The response body (possibly a WebDAV `DAV:error` document).
        body: ServerText,
        /// When the server said to come back, from [`engine_http::Sent::stated_wait`]. Stalwart
        /// names one on a quota refusal (`Retry-After: 2688` on a full blob store); no DAV
        /// RFC requires it, so this is frequently `None` and a derived backoff decides.
        retry_after: Option<core::time::Duration>,
    },

    /// A WebDAV response body was not the XML the protocol requires.
    #[error("malformed WebDAV XML: {0}")]
    Xml(String),

    /// An iCalendar object resource (RFC 5545) could not be parsed.
    #[error("malformed iCalendar: {0}")]
    Ical(String),

    /// A response was structurally not a valid WebDAV multistatus (e.g. a
    /// `response` with no `href`, or a `PROPFIND` that returned no collections).
    #[error("malformed CalDAV response: {0}")]
    Protocol(String),

    /// A listing the server cut short, which cannot be continued: it stopped at a limit
    /// (a `507` for the request-URI, RFC 6578 §3.6) and gave no token to ask for the rest with,
    /// or kept answering the same page. What came back is a part of the collection, and a host
    /// that took it for all would delete the rest. Permanent: asking again meets the same limit.
    #[error("the server listed only part of the collection: {0}")]
    Incomplete(String),

    /// A create (`PUT` with `If-None-Match: *`) answered with a `2xx` other than `201`, after which
    /// nothing is at the address: the server stored no object of its own. Yahoo's CardDAV folds a
    /// card into another of the same name so (YAHOO-19). Permanent: sent again, it is folded again.
    /// Carries the status the server answered.
    #[error("the server answered the create with HTTP {0} and stored nothing")]
    NotStored(u16),

    /// The server asked for credentials only in schemes this account's credential cannot answer:
    /// a `401` whose challenges are all, say, `Digest` or `Negotiate`, or `Bearer` for a password;
    /// the credential was never sent. Or it asked for `Basic` and refused the token it was given
    /// (a token answers `Basic`, since Google asks so and takes one, GOOGLE-5) with another
    /// challenge that does not ask for one. Either way this says nothing about whether the
    /// credential is good, and asking the person for it again would not help. Carries the schemes
    /// offered.
    #[error("the server asks for an authentication method this account cannot use: {0}")]
    UnsupportedAuthentication(String),

    /// The credential could not be presented, or not replaced: the account's
    /// [`CredentialSource`](engine_provider::CredentialSource) did not permit the origin, had no
    /// credential to give, or did not answer within the request's deadline; the engine refused
    /// the origin (plaintext HTTP, except to loopback from an account configured there), whether
    /// configured or one discovery would move to; or the credential is of a kind HTTP cannot
    /// present (an administrator acting as another account). In each of those nothing was sent.
    /// When the source fails as it is asked to replace a credential the server refused with a
    /// `401`, a request was sent and refused, and this takes the `401`'s place. Classified as the
    /// source classified it, and `Permanent` for a refusal. As a [`ProviderError`] it is the
    /// source's own, which says that no credential could be had
    /// ([`ProviderError::is_credential_failure`]).
    #[error("no credential to present: {0}")]
    Credential(ProviderError),

    /// A write that may have been applied: its request may have reached the server and no
    /// answer of the server's own came back. Becomes [`ProviderError::needs_confirmation`].
    #[error("{0}; the change may have been applied")]
    Unconfirmed(Box<CalDavError>),
}

/// Carries an `engine-ical` parse failure into the CalDAV taxonomy as
/// [`CalDavError::Ical`], so `?` works on the parser's `Result` throughout this crate
/// and the classification (`Permanent` — a malformed resource is skipped, never
/// retried) stays in one place.
impl From<engine_ical::IcalError> for CalDavError {
    fn from(err: engine_ical::IcalError) -> Self {
        Self::Ical(err.detail().to_owned())
    }
}

impl CalDavError {
    /// Builds a [`CalDavError::Status`].
    pub(crate) fn status(status: u16, body: impl Into<String>) -> Self {
        Self::Status {
            status,
            body: ServerText::from(body.into()),
            retry_after: None,
        }
    }

    /// Records when the server said this would clear, from [`engine_http::Sent::stated_wait`].
    #[must_use]
    pub(crate) fn with_retry_after(mut self, wait: Option<core::time::Duration>) -> Self {
        if let Self::Status { retry_after, .. } = &mut self {
            *retry_after = wait;
        }
        self
    }

    /// When the server said to come back, if it said.
    #[must_use]
    pub(crate) fn retry_after(&self) -> Option<core::time::Duration> {
        match self {
            Self::Status { retry_after, .. } => *retry_after,
            _ => None,
        }
    }

    /// Builds a [`CalDavError::Xml`].
    pub(crate) fn xml(detail: impl Into<String>) -> Self {
        Self::Xml(detail.into())
    }

    /// Builds a [`CalDavError::Ical`].
    pub(crate) fn ical(detail: impl Into<String>) -> Self {
        Self::Ical(detail.into())
    }

    /// Builds a [`CalDavError::Incomplete`].
    pub(crate) fn incomplete(detail: impl Into<String>) -> Self {
        Self::Incomplete(detail.into())
    }

    /// Builds a [`CalDavError::Protocol`].
    pub(crate) fn protocol(detail: impl Into<String>) -> Self {
        Self::Protocol(detail.into())
    }

    /// What this error means as the end of a `PUT` or `DELETE`: [`Unconfirmed`](Self::Unconfirmed)
    /// where the write may have been applied, and itself where it was not.
    ///
    /// It may have been applied when the request may have reached the server and the
    /// exchange then failed, a reply that never came included, and when a gateway answered
    /// `502` or `504`: those say the server behind it gave no answer, not that it refused.
    /// Every other status is the server's own answer, so the write was not applied. A
    /// connect or handshake that never completed sent nothing.
    #[must_use]
    pub(crate) fn after_write(self) -> Self {
        let unknown = match &self {
            Self::Transport(err) => err.may_have_been_received(),
            Self::Status { status, .. } => engine_http::gateway_without_answer(*status),
            Self::Xml(_)
            | Self::Ical(_)
            | Self::Protocol(_)
            | Self::Incomplete(_)
            | Self::NotStored(_)
            | Self::UnsupportedAuthentication(_)
            | Self::Credential(_)
            | Self::Unconfirmed(_) => false,
        };
        if unknown {
            Self::Unconfirmed(Box::new(self))
        } else {
            self
        }
    }

    /// [`after_write`](Self::after_write) for a `method` that writes: a free/busy `POST` asks and
    /// applies nothing, so a lost answer is not an unconfirmed write.
    #[must_use]
    pub(crate) fn after_write_of(self, method: crate::transport::DavMethod) -> Self {
        if method == crate::transport::DavMethod::Post {
            self
        } else {
            self.after_write()
        }
    }

    /// The engine-neutral class this protocol error maps to.
    #[must_use]
    pub fn failure_class(&self) -> FailureClass {
        match self {
            Self::Transport(e) => transport_class(e),
            Self::Status { status, body, .. } => status_class(*status, body.as_str()),
            // A malformed response/object is a protocol-level incompatibility:
            // retrying the same request will not fix it.
            // An authentication method the credential cannot answer is permanent too: neither
            // a retry nor a new password changes what the server wants.
            Self::Xml(_)
            | Self::Ical(_)
            | Self::Protocol(_)
            | Self::Incomplete(_)
            | Self::NotStored(_)
            | Self::UnsupportedAuthentication(_) => FailureClass::Permanent,
            // The source's own class: a broker that is down is retried, consent that is gone is
            // the person's to give again.
            Self::Credential(source) => source.class(),
            // Never retried as it stands: the first attempt may have landed.
            Self::Unconfirmed(_) => FailureClass::InvalidState,
        }
    }
}

/// Maps an HTTP status (with the body, for the sync-token precondition) to a
/// [`FailureClass`].
fn status_class(status: u16, body: &str) -> FailureClass {
    match status {
        // RFC 6578 §3.2: an invalid `sync-token` yields `403`/`409` carrying the
        // `DAV:valid-sync-token` precondition *element* — the scope must resync from
        // a snapshot rather than retry the delta unchanged. Matched as an element
        // (not a substring), so a genuine 403 merely mentioning the phrase is not
        // misclassified.
        403 | 409 if crate::dav::has_precondition(body, "valid-sync-token") => {
            FailureClass::NeedsResync
        }
        401 => FailureClass::Authentication,
        // Stalwart's concurrency refusal, which the send funnel has already waited out and is
        // still a throttle when it gives up (`throttle.rs`).
        400 if crate::throttle::is_concurrency_limit(body) => FailureClass::RateLimited,
        // A `412` naming a CalDAV or CardDAV precondition is the server refusing the object
        // itself, which is how Stalwart refuses one (`docs/spec-deviations.md`, STALWART-2):
        // sending it again is refused again.
        412 if crate::write_refusal::names_object_precondition(body) => FailureClass::Permanent,
        // `412 Precondition Failed` is an `If-Match`/ETag write conflict (RFC 4791
        // §5.3.2); a `409 Conflict` without the sync-token precondition is a
        // write-ordering conflict.
        409 | 412 => FailureClass::Conflict,
        // `501 Not Implemented`: the server does not do what was asked (RFC 9110 §15.6.2), which a
        // retry asks again. Before the server errors, which may pass.
        501 => FailureClass::Permanent,
        423 | 500..=599 => FailureClass::Retryable, // Locked (RFC 4918 §11.3), or server error.
        429 => FailureClass::RateLimited,
        // A plain `403`, `404`, and anything else will not succeed unchanged.
        _ => FailureClass::Permanent,
    }
}

/// Maps a failed exchange to a [`FailureClass`]: a body that did not decode is a protocol
/// problem; every other failure, a server gone quiet included, is transient.
fn transport_class(err: &engine_http::SendError) -> FailureClass {
    if err.is_decode() {
        FailureClass::Permanent
    } else {
        FailureClass::Retryable
    }
}

/// A client error outside any exchange, such as a client that could not be built.
impl From<reqwest::Error> for CalDavError {
    fn from(err: reqwest::Error) -> Self {
        Self::Transport(err.into())
    }
}

impl From<engine_provider::CredentialFailure> for CalDavError {
    fn from(failure: engine_provider::CredentialFailure) -> Self {
        Self::Credential(failure.into_error())
    }
}

impl From<CalDavError> for ProviderError {
    fn from(err: CalDavError) -> Self {
        // The source's own error, passed through as it gave it: its class, and a rate limit's
        // instant with it.
        if let CalDavError::Credential(source) = err {
            return source;
        }
        let detail = err.to_string();
        err.into_provider_error(detail)
    }
}

impl CalDavError {
    /// This failure as a [`ProviderError`] saying `detail`: the classification is this
    /// error's whatever the words, so a caller that names its own service (Talk) keeps it.
    pub(crate) fn into_provider_error(self, detail: String) -> ProviderError {
        if let CalDavError::Credential(source) = self {
            return source;
        }
        if matches!(self, CalDavError::Unconfirmed(_)) {
            return self.carrying(ProviderError::needs_confirmation(detail));
        }
        let class = self.failure_class();
        // A rate limit is the one class that carries *when*: the outbox obeys a provider's
        // instant outright, past its own derived cap, and a host schedules from it.
        let error = if class == FailureClass::RateLimited {
            ProviderError::rate_limited(detail, self.retry_after().map(Into::into))
        } else {
            ProviderError::new(class, detail)
        };
        self.carrying(error)
    }
}

impl CalDavError {
    /// This failure as a [`ProviderError`] that says what kind of failure it was and nothing
    /// else: its class, an HTTP status, and `what` the caller was doing.
    ///
    /// For the import and collection paths, whose errors reach a host's logs and reports: a
    /// server's error text can echo what it was sent (an event's summary, a card's name), so
    /// neither it nor this error is attached. The classification is the same as
    /// [`From<CalDavError>`](ProviderError)'s, rate-limit wait and unconfirmed write included.
    pub(crate) fn content_free(self, what: &str) -> ProviderError {
        let detail = match &self {
            Self::Status { status, .. } => format!("{what}: the server answered HTTP {status}"),
            Self::Transport(_) => format!("{what}: the exchange with the server failed"),
            Self::Xml(_) | Self::Protocol(_) => {
                format!("{what}: the server's answer was malformed")
            }
            Self::Incomplete(_) => format!("{what}: the server listed only part of the collection"),
            Self::NotStored(status) => {
                format!("{what}: the server answered HTTP {status} and stored nothing")
            }
            Self::Ical(_) => format!("{what}: the object is not valid iCalendar"),
            Self::UnsupportedAuthentication(_) => {
                format!("{what}: the server asks for an authentication method this account lacks")
            }
            Self::Credential(_) => format!("{what}: no credential could be presented"),
            Self::Unconfirmed(_) => {
                format!("{what}: no answer came back, so it may have been applied")
            }
        };
        // The source's facts (its class, a rate limit's instant, that no credential could be
        // had); its words are its own, and stay out of a report that must carry no server or
        // broker text.
        if let Self::Credential(source) = &self {
            return source.reworded(detail);
        }
        let cause = self.cause();
        if matches!(self, Self::Unconfirmed(_)) {
            return ProviderError::needs_confirmation(detail).with_cause(cause);
        }
        let class = self.failure_class();
        if class == FailureClass::RateLimited {
            return ProviderError::rate_limited(detail, self.retry_after().map(Into::into))
                .with_cause(cause);
        }
        ProviderError::new(class, detail).with_cause(cause)
    }
}

#[cfg(test)]
#[path = "error_cause_tests.rs"]
mod cause_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_status_maps_to_class() {
        assert_eq!(
            CalDavError::status(401, "denied").failure_class(),
            FailureClass::Authentication
        );
        assert_eq!(
            CalDavError::status(429, "slow").failure_class(),
            FailureClass::RateLimited
        );
        assert_eq!(
            CalDavError::status(503, "down").failure_class(),
            FailureClass::Retryable
        );
        assert_eq!(
            CalDavError::status(412, "etag").failure_class(),
            FailureClass::Conflict
        );
        assert_eq!(
            CalDavError::status(404, "gone").failure_class(),
            FailureClass::Permanent
        );
    }

    /// A `501 Not Implemented` is the server saying it does not do what was asked (RFC 9110
    /// §15.6.2): a CardDAV `PROPFIND` to a server with no address books. Asking again is asking
    /// for the same refusal, so it is no server error that may pass.
    #[test]
    fn a_method_the_server_does_not_implement_is_permanent() {
        assert_eq!(
            CalDavError::status(501, "").failure_class(),
            FailureClass::Permanent
        );
        assert_eq!(
            CalDavError::status(500, "").failure_class(),
            FailureClass::Retryable
        );
    }

    #[test]
    fn invalid_sync_token_precondition_triggers_resync() {
        // RFC 6578 §3.2: the server rejects a stale token with this precondition,
        // and the engine must recover to a full snapshot.
        let body =
            "<?xml version=\"1.0\"?><D:error xmlns:D=\"DAV:\"><D:valid-sync-token/></D:error>";
        assert_eq!(
            CalDavError::status(403, body).failure_class(),
            FailureClass::NeedsResync
        );
        assert_eq!(
            CalDavError::status(409, body).failure_class(),
            FailureClass::NeedsResync
        );
        // A plain 403 with no such precondition is a permanent authorization error.
        assert_eq!(
            CalDavError::status(403, "Forbidden").failure_class(),
            FailureClass::Permanent
        );
        // A genuine 403 whose body merely *mentions* the phrase in prose (not as a
        // precondition element) must NOT be misclassified as a resync.
        assert_eq!(
            CalDavError::status(403, "You lack a valid-sync-token privilege here").failure_class(),
            FailureClass::Permanent
        );
    }

    #[test]
    fn malformed_payloads_are_permanent() {
        assert_eq!(
            CalDavError::xml("unexpected eof").failure_class(),
            FailureClass::Permanent
        );
        assert_eq!(
            CalDavError::ical("no VEVENT").failure_class(),
            FailureClass::Permanent
        );
        assert_eq!(
            CalDavError::protocol("response without href").failure_class(),
            FailureClass::Permanent
        );
    }

    /// Every kind of failure keeps its class and says nothing the server said.
    #[test]
    fn a_content_free_error_keeps_the_class_and_drops_the_words() {
        let said = "SUMMARY:private";
        let cases = [
            (CalDavError::status(404, said), FailureClass::Permanent),
            (CalDavError::xml(said), FailureClass::Permanent),
            (CalDavError::protocol(said), FailureClass::Permanent),
            (CalDavError::ical(said), FailureClass::Permanent),
            (
                CalDavError::UnsupportedAuthentication(said.to_owned()),
                FailureClass::Permanent,
            ),
            (
                CalDavError::Transport(engine_http::SendError::withheld(said.to_owned())),
                FailureClass::Retryable,
            ),
        ];
        for (error, class) in cases {
            let quiet = error.content_free("importing");
            assert_eq!(quiet.class(), class);
            assert!(!quiet.detail().contains("private"), "{}", quiet.detail());
            assert!(std::error::Error::source(&quiet).is_none());
        }
        let wait = core::time::Duration::from_secs(31);
        let throttled = CalDavError::status(429, said)
            .with_retry_after(Some(wait))
            .content_free("importing");
        assert_eq!(throttled.class(), FailureClass::RateLimited);
        assert!(throttled.retry_after().is_some());
        let lost = CalDavError::Unconfirmed(Box::new(CalDavError::status(504, said)));
        assert!(lost.content_free("importing").requires_confirmation());
    }

    #[test]
    fn converts_into_classified_provider_error_with_source() {
        let body = "<D:error xmlns:D=\"DAV:\"><D:valid-sync-token/></D:error>";
        let provider: ProviderError = CalDavError::status(403, body).into();
        assert_eq!(provider.class(), FailureClass::NeedsResync);
        assert!(provider.requires_resync());
        assert!(std::error::Error::source(&provider).is_some());
    }
}
