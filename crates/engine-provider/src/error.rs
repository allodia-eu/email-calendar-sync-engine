//! Provider failure classification.
//!
//! An adapter translates its concrete protocol error (a JMAP method error or
//! `SetError`, an HTTP status, a transport failure) into a [`ProviderError`]
//! carrying an engine-neutral [`FailureClass`]. Callers switch on the class — the
//! same taxonomy the store and outbox use (`providers.md`,
//! `store-and-sync.md`) — and **never** on the provider kind.
//!
//! The classification itself lives in `engine-core` ([`FailureClass`]); this type
//! pairs it with human context, an optional retry delay (for rate limits), and an
//! optional wrapped source so the original protocol error stays inspectable.

use core::fmt;

use engine_core::{error::FailureClass, time::Duration};

use crate::cause::FailureCause;

/// A boxed underlying error, kept so the original protocol/transport failure is
/// still reachable through [`std::error::Error::source`].
type BoxError = Box<dyn std::error::Error + Send + Sync + 'static>;

/// What a failure says of the one item asked for, where it says anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ItemFault {
    /// Never to be had ([`ProviderError::item_unavailable`]).
    Unavailable,
    /// Not converted this time ([`ProviderError::unconvertible_source`]).
    Unconvertible,
    /// Not mail ([`ProviderError::not_a_message`]).
    NotAMessage,
}

/// A classified provider failure.
///
/// Construct one through a class-named constructor ([`ProviderError::authentication`],
/// [`ProviderError::rate_limited`], …) so the [`FailureClass`] and the message stay
/// in sync. [`ProviderError::class`] is what callers branch on.
#[derive(Debug)]
pub struct ProviderError {
    class: FailureClass,
    detail: String,
    retry_after: Option<Duration>,
    confirmation_needed: bool,
    pub(crate) message_refused: bool,
    item_fault: Option<ItemFault>,
    target_refusal: Option<TargetRefusal>,
    credential_failure: Option<CredentialFailureKind>,
    cause: Option<FailureCause>,
    source: Option<BoxError>,
}

pub use crate::refusal::{CredentialFailureKind, TargetRefusal};

impl ProviderError {
    /// Creates an error with an explicit class and message.
    #[must_use]
    pub fn new(class: FailureClass, detail: impl Into<String>) -> Self {
        Self {
            class,
            detail: detail.into(),
            retry_after: None,
            confirmation_needed: false,
            message_refused: false,
            item_fault: None,
            target_refusal: None,
            credential_failure: None,
            cause: None,
            source: None,
        }
    }

    /// A transient server-side failure, safe to retry after backoff
    /// ([`FailureClass::Retryable`]).
    #[must_use]
    pub fn retryable(detail: impl Into<String>) -> Self {
        Self::new(FailureClass::Retryable, detail)
    }

    /// The provider is throttling or the account is over quota
    /// ([`FailureClass::RateLimited`]); retry after `retry_after`.
    #[must_use]
    pub fn rate_limited(detail: impl Into<String>, retry_after: Option<Duration>) -> Self {
        Self {
            retry_after,
            ..Self::new(FailureClass::RateLimited, detail)
        }
    }

    /// Credentials are missing, invalid, or expired ([`FailureClass::Authentication`]);
    /// the host must re-auth before the call can succeed.
    #[must_use]
    pub fn authentication(detail: impl Into<String>) -> Self {
        Self::new(FailureClass::Authentication, detail)
    }

    /// An optimistic-concurrency conflict ([`FailureClass::Conflict`]); refetch and
    /// recompute before retrying.
    #[must_use]
    pub fn conflict(detail: impl Into<String>) -> Self {
        Self::new(FailureClass::Conflict, detail)
    }

    /// The operation is invalid in the resource's current state
    /// ([`FailureClass::InvalidState`]); not retryable as-is.
    #[must_use]
    pub fn invalid_state(detail: impl Into<String>) -> Self {
        Self::new(FailureClass::InvalidState, detail)
    }

    /// The cursor cannot produce a delta and the scope must be fully resynced
    /// ([`FailureClass::NeedsResync`] — JMAP `cannotCalculateChanges`).
    #[must_use]
    pub fn needs_resync(detail: impl Into<String>) -> Self {
        Self::new(FailureClass::NeedsResync, detail)
    }

    /// A permanent failure that will never succeed unchanged
    /// ([`FailureClass::Permanent`]).
    #[must_use]
    pub fn permanent(detail: impl Into<String>) -> Self {
        Self::new(FailureClass::Permanent, detail)
    }

    /// The provider can never serve this one item, however often it is asked, while the
    /// account and its other items are unaffected ([`FailureClass::Permanent`]): a message
    /// the server stored but cannot give back, or one a target will never import (too large,
    /// filed in too many mailboxes). A caller may stop asking for it. A permanent
    /// failure without this flag may be about the whole account or the request, and says
    /// nothing about the item.
    #[must_use]
    pub fn item_unavailable(detail: impl Into<String>) -> Self {
        Self {
            item_fault: Some(ItemFault::Unavailable),
            ..Self::new(FailureClass::Permanent, detail)
        }
    }

    /// The server stored a message but could not produce its source this time
    /// ([`FailureClass::Retryable`]): Exchange answers so while it has not finished converting
    /// the message, and for a message it never can. Asking again may succeed, so a host retries
    /// first; one that keeps failing is a candidate for
    /// [`MessageRebuilder`](crate::MessageRebuilder), where the adapter has one. Not
    /// [`item_unavailable`](Self::item_unavailable): that says no retry will help.
    #[must_use]
    pub fn unconvertible_source(detail: impl Into<String>) -> Self {
        Self {
            item_fault: Some(ItemFault::Unconvertible),
            ..Self::new(FailureClass::Retryable, detail)
        }
    }

    /// The item a mail listing named is not a message ([`FailureClass::Permanent`]): a contact
    /// or other item Exchange keeps in a mail folder, whose source is not RFC 5322 mail. It is
    /// no mail to copy, whatever a target would say; a host skips it. Not
    /// [`item_unavailable`](Self::item_unavailable), which is about mail that cannot be had.
    #[must_use]
    pub fn not_a_message(detail: impl Into<String>) -> Self {
        Self {
            item_fault: Some(ItemFault::NotAMessage),
            ..Self::new(FailureClass::Permanent, detail)
        }
    }

    /// The outcome of a write is **unknown** and it must not be blindly retried: the server may
    /// have carried it out, and no answer says so. The answer was lost or could not be read, or it
    /// is a server error that refuses nothing (`providers.md`). Classified
    /// [`FailureClass::InvalidState`] so it is never plain-retryable.
    ///
    /// The outbox records it as
    /// [`PendingOutcome::NeedsConfirmation`](engine_core::write::PendingOutcome::NeedsConfirmation)
    /// and never repeats it: a send is held until its copy syncs back or the user resolves it, and
    /// any other change is let go, its caller told that it may have been made. On a write, every
    /// failure that is **not** this one means the write was not made.
    #[must_use]
    pub fn needs_confirmation(detail: impl Into<String>) -> Self {
        Self {
            confirmation_needed: true,
            ..Self::new(FailureClass::InvalidState, detail)
        }
    }

    /// This failure as the end of a write an earlier step of which was made: the object is neither
    /// as it was nor as asked, so the write must not be repeated from its start, whatever class the
    /// step failed with ([`needs_confirmation`](Self::needs_confirmation)). Keeps the cause.
    #[must_use]
    pub fn after_a_step_was_made(self) -> Self {
        if self.confirmation_needed {
            return self;
        }
        Self {
            class: FailureClass::InvalidState,
            detail: format!("{}; an earlier step of the change was made", self.detail),
            retry_after: None,
            confirmation_needed: true,
            message_refused: false,
            ..self
        }
    }

    /// The target refused because of its own state, for `reason`
    /// ([`FailureClass::InvalidState`]): not retryable as it stands and with no wait to name,
    /// since the target's state must change first. Its detail is the engine's own words for
    /// the reason, never the server's.
    #[must_use]
    pub fn refused_by_target(reason: TargetRefusal) -> Self {
        Self {
            target_refusal: Some(reason),
            ..Self::new(FailureClass::InvalidState, reason.detail())
        }
    }

    /// A folder name the target will not take, whether its transport cannot carry it (refused
    /// before anything is sent) or the server refused it:
    /// [`InvalidState`](FailureClass::InvalidState) with [`TargetRefusal::NameRefused`]. `detail`
    /// is the engine's own words for the rule, never the name or the server's text.
    #[must_use]
    pub fn refused_name(detail: impl Into<String>) -> Self {
        Self {
            target_refusal: Some(TargetRefusal::NameRefused),
            ..Self::new(FailureClass::InvalidState, detail)
        }
    }

    /// Why the target refused, where it was its own state
    /// ([`refused_by_target`](Self::refused_by_target)).
    #[must_use]
    pub fn target_refusal(&self) -> Option<TargetRefusal> {
        self.target_refusal
    }

    /// Whether no credential could be had for the operation, so the failure lies with the
    /// credential and not with the server or the way to it: the
    /// [credential source](crate::CredentialSource) failed, or did not answer within the
    /// engine's deadline; it did not [permit](crate::CredentialSource::permits) the origin; or
    /// the engine refused to present the credential, to that origin or in that form. Nothing
    /// went out with a credential, except a request the server had just refused, when the source
    /// then failed to give a replacement.
    ///
    /// The [class](Self::class) is still the source's and still says what to do (a broker that
    /// is down is `Retryable`, consent that is gone is `Authentication`); this says where the
    /// failure lies. A host that renews its connection after a `Retryable` failure, for a
    /// keep-alive socket that died in the meantime, does not renew it for this one: the
    /// connection is sound, and repeating the request at once meets the same source. Set where
    /// the engine asks the source ([`CredentialFailure`](crate::CredentialFailure)), and the
    /// same on every adapter and every operation. A server refusing a credential, or offering
    /// no way to present it, is the server's answer and is not this.
    #[must_use]
    pub fn is_credential_failure(&self) -> bool {
        self.credential_failure.is_some()
    }

    /// Where the failure to have a credential lies, where it is one
    /// ([`is_credential_failure`](Self::is_credential_failure)): the source, the origin, the
    /// credential's form, or the account. The class says what to do about the source's own
    /// failure; the kind says what a person must change for the others, so a host can word its
    /// answer without reading the detail. Set by the same
    /// [`CredentialFailure`](crate::CredentialFailure) constructors that mark the failure.
    #[must_use]
    pub fn credential_failure(&self) -> Option<CredentialFailureKind> {
        self.credential_failure
    }

    /// Whether this failure, met by one item of a batch, reaches every item after it, so the
    /// batch ends here rather than send (or ask the credential source) again for each: a
    /// throttle, a credential the server refused, or no credential at all
    /// ([`is_credential_failure`](Self::is_credential_failure), whatever its class: a source
    /// that is down or hung would cost every later item another ask and its deadline). A failure
    /// about one item, or about one exchange, ends nothing.
    ///
    /// The one rule for every loop that sends item by item: an import's batch
    /// (`import::not_sent` answers the items after it), and a
    /// rule-by-rule write of an account's rules.
    ///
    /// # Examples
    ///
    /// ```
    /// use engine_provider::ProviderError;
    ///
    /// assert!(ProviderError::rate_limited("429", None).ends_batch());
    /// assert!(!ProviderError::item_unavailable("too large").ends_batch());
    /// ```
    #[must_use]
    pub fn ends_batch(&self) -> bool {
        self.credential_failure.is_some()
            || matches!(
                self.class,
                FailureClass::RateLimited | FailureClass::Authentication
            )
    }

    /// The same failure under `detail`, without its source: every fact a caller reads (the
    /// class, the wait, [`requires_confirmation`](Self::requires_confirmation),
    /// [`refused_the_message`](Self::refused_the_message),
    /// [`is_item_unavailable`](Self::is_item_unavailable),
    /// [`target_refusal`](Self::target_refusal),
    /// [`credential_failure`](Self::credential_failure)) is kept, and only the words
    /// change. For an adapter that must not pass on a server's words, or that answers several
    /// items with one failure of the whole request or session: since it keeps
    /// [`is_item_unavailable`](Self::is_item_unavailable) and
    /// [`requires_confirmation`](Self::requires_confirmation), a failure about one item is never
    /// fanned out to the others with it.
    ///
    /// # Examples
    ///
    /// ```
    /// use engine_core::{error::FailureClass, time::Duration};
    /// use engine_provider::ProviderError;
    ///
    /// let wait: Duration = "PT30S".parse().unwrap();
    /// let throttled = ProviderError::rate_limited("the server's own words", Some(wait));
    /// let reworded = throttled.reworded("not stored: HTTP 429");
    /// assert_eq!(reworded.class(), FailureClass::RateLimited);
    /// assert_eq!(reworded.retry_after(), Some(wait));
    /// assert_eq!(reworded.detail(), "not stored: HTTP 429");
    /// ```
    #[must_use]
    pub fn reworded(&self, detail: impl Into<String>) -> Self {
        Self {
            class: self.class,
            detail: detail.into(),
            retry_after: self.retry_after,
            confirmation_needed: self.confirmation_needed,
            message_refused: self.message_refused,
            item_fault: self.item_fault,
            target_refusal: self.target_refusal,
            credential_failure: self.credential_failure,
            cause: self.cause.clone(),
            source: None,
        }
    }

    /// This failure, as one where no credential could be had, for the reason `kind` names
    /// ([`credential_failure`](Self::credential_failure)). Only
    /// [`CredentialFailure`](crate::CredentialFailure) marks one, so the fact has one source.
    ///
    /// Only the class, the words, the wait and the source chain carry over. The other facts are
    /// about a request that went out (may it have been applied, will the target ever take this
    /// item, did its state refuse), and nothing went out: a source answering
    /// [`needs_confirmation`](Self::needs_confirmation) must not park a send that never left.
    pub(crate) fn of_credential(self, kind: CredentialFailureKind) -> Self {
        Self {
            confirmation_needed: false,
            message_refused: false,
            item_fault: None,
            target_refusal: None,
            credential_failure: Some(kind),
            ..self
        }
    }

    /// Attaches what the server answered ([`FailureCause`]), or nothing where the failure came
    /// with no answer to read. Adapters set it where they build the error, from their one
    /// reading of the answer.
    #[must_use]
    pub fn with_cause(mut self, cause: Option<FailureCause>) -> Self {
        self.cause = cause;
        self
    }

    /// What the server answered, as a status and a machine code and nothing it wrote in prose:
    /// safe to log, show and send on. `None` where no answer is behind the failure (a
    /// credential that could not be had, a connection that never opened, a refusal made before
    /// anything was sent) or the adapter has none to give. Unlike the [detail](Self::detail), it
    /// is the same on every attempt of the same refusal, so a host may key on it.
    ///
    /// Kept by [`reworded`](Self::reworded), so a failure told in the engine's own words still
    /// says what the server answered.
    ///
    /// # Examples
    ///
    /// ```
    /// use engine_provider::{FailureCause, ProviderError};
    ///
    /// let cause = FailureCause::http(403).with_code("ErrorAccessDenied");
    /// let refused = ProviderError::permanent("denied").with_cause(Some(cause.clone()));
    /// assert_eq!(refused.cause(), Some(&cause));
    /// assert_eq!(refused.reworded("in our words").cause(), Some(&cause));
    /// assert_eq!(ProviderError::permanent("denied").cause(), None);
    /// ```
    #[must_use]
    pub fn cause(&self) -> Option<&FailureCause> {
        self.cause.as_ref()
    }

    /// Attaches the underlying protocol/transport error as the
    /// [`source`](std::error::Error::source).
    #[must_use]
    pub fn with_source(mut self, source: impl Into<BoxError>) -> Self {
        self.source = Some(source.into());
        self
    }

    /// The engine-neutral failure class callers branch on.
    #[must_use]
    pub fn class(&self) -> FailureClass {
        self.class
    }

    /// The human-facing detail message.
    #[must_use]
    pub fn detail(&self) -> &str {
        &self.detail
    }

    /// The delay to wait before retrying, when the provider supplied one.
    #[must_use]
    pub fn retry_after(&self) -> Option<Duration> {
        self.retry_after
    }

    /// Whether the operation may be retried unchanged after a backoff.
    #[must_use]
    pub fn is_retryable(&self) -> bool {
        self.class.is_retryable()
    }

    /// Whether the failure means the scope must be fully resynced.
    #[must_use]
    pub fn requires_resync(&self) -> bool {
        self.class.requires_resync()
    }

    /// Whether the outcome is unknown, so the write must not be repeated blindly
    /// ([`needs_confirmation`](Self::needs_confirmation)).
    #[must_use]
    pub fn requires_confirmation(&self) -> bool {
        self.confirmation_needed
    }

    /// Whether the provider can never serve the item asked for
    /// ([`item_unavailable`](Self::item_unavailable)).
    #[must_use]
    pub fn is_item_unavailable(&self) -> bool {
        self.item_fault == Some(ItemFault::Unavailable)
    }

    /// Whether the item is not a message at all ([`not_a_message`](Self::not_a_message)).
    #[must_use]
    pub fn is_not_a_message(&self) -> bool {
        self.item_fault == Some(ItemFault::NotAMessage)
    }

    /// Whether the server could not produce a stored message's source
    /// ([`unconvertible_source`](Self::unconvertible_source)).
    #[must_use]
    pub fn is_unconvertible_source(&self) -> bool {
        self.item_fault == Some(ItemFault::Unconvertible)
    }
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} provider error: {}", self.class, self.detail)
    }
}

impl std::error::Error for ProviderError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source
            .as_ref()
            .map(|boxed| boxed.as_ref() as &(dyn std::error::Error + 'static))
    }
}

/// The result type provider methods return.
pub type ProviderResult<T> = Result<T, ProviderError>;

/// The error every unimplemented [`Provider`](crate::Provider) default returns: the
/// adapter does not speak this part of the trait. `what` names the missing half —
/// "mail writes", "calendar sync" — and reads as
/// `provider does not support {what}`.
pub(crate) fn unsupported(what: &str) -> ProviderError {
    ProviderError::invalid_state(format!("provider does not support {what}"))
}

#[cfg(test)]
#[path = "error_tests.rs"]
mod tests;
