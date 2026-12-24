//! Why a failure happened where the class cannot say: [`CredentialFailureKind`],
//! [`TargetRefusal`] and a [refused message](ProviderError::refused_the_message). Split from
//! `error.rs` for the 500-line limit.

use crate::ProviderError;

impl ProviderError {
    /// This failure of a submission, as the server's answer about the message itself
    /// ([`refused_the_message`](Self::refused_the_message)). For an adapter whose protocol has
    /// such an answer, set where it reads it.
    #[must_use]
    pub fn of_refused_message(mut self) -> Self {
        self.message_refused = true;
        self
    }

    /// Whether the server, asked to send this message, answered that it does not take **this
    /// message**: a JMAP `notCreated` for the message or its submission, or a `4xx` or `5xx`
    /// reply to the end of an SMTP message. The message is not on its way, and no late answer can
    /// say otherwise. The [class](Self::class) still says whether to send it again.
    ///
    /// `false` is not the opposite. A failure of the whole call, request or exchange (a JMAP
    /// method error, any HTTP status, a timeout, an answer that cannot be read) is not about the
    /// message, whatever its class or [cause](Self::cause), which can be the same as a refused
    /// message's. Where such a failure leaves the outcome open it
    /// [requires confirmation](Self::requires_confirmation), which a refused message never does.
    ///
    /// It is a fact of this error value alone. A sync host has it where the call that sent the
    /// message returns the error. The outbox stores the class of a failed send, and neither this
    /// nor the [detail](Self::detail), so a queued send read back later, or sent by a drain pass,
    /// does not say it.
    ///
    /// # Examples
    ///
    /// ```
    /// use engine_provider::ProviderError;
    ///
    /// let refused = ProviderError::permanent("554").of_refused_message();
    /// assert!(refused.reworded("not sent").refused_the_message());
    /// assert!(!ProviderError::permanent("554").refused_the_message());
    /// ```
    #[must_use]
    pub fn refused_the_message(&self) -> bool {
        self.message_refused
    }
}

/// Where a failure to have a credential lies ([`ProviderError::credential_failure`]): what a
/// host must change, which the [class](ProviderError::class) cannot say. One kind per situation,
/// the same on every adapter and every protocol.
///
/// # Examples
///
/// ```
/// use engine_provider::{CredentialFailure, CredentialFailureKind, ProviderError};
///
/// let refused: ProviderError = CredentialFailure::refused_origin("plaintext off loopback").into();
/// assert_eq!(
///     refused.credential_failure(),
///     Some(CredentialFailureKind::Insecure)
/// );
/// assert!(refused.is_credential_failure());
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CredentialFailureKind {
    /// The [credential source](crate::CredentialSource) failed, or did not answer within the
    /// engine's deadline. Its [class](ProviderError::class) says what to do: a broker or token
    /// endpoint that is down is `Retryable`, consent that is gone is `Authentication`, a
    /// throttled token endpoint is `RateLimited`.
    Source,
    /// The credential would leave TLS because the address the account is configured with is
    /// plaintext HTTP off loopback. The engine's own rule, which no source can loosen. A secure
    /// (`https`) address for the account clears it; no new password or sign-in can.
    Insecure,
    /// The credential would leave TLS on an address other than the configured one, from an
    /// account whose configured address the rule accepts (`https`, or plaintext loopback): a
    /// redirect from HTTPS to plaintext on another host or port, or back to the URL that issued
    /// it; a discovery step, a session or a link naming plaintext HTTP off loopback, or a
    /// CalDAV shared calendar's principal the host stored in plaintext; or plaintext loopback
    /// named to an account not configured there. The engine's own rule, as for
    /// [`Insecure`](Self::Insecure), but the configured address itself passes it. Usually the
    /// server's operator clears it, by serving that address over TLS (the address is not in the
    /// error). Pointing the account straight at a secure address for the same service, where
    /// one exists (the `https` form of a host a well-known address redirects to in plaintext),
    /// or replacing a stored principal (by discovering again), clears it too. No new password
    /// or sign-in can.
    LedToInsecure,
    /// The host's policy does not let the credential go to the origin the request is for: the
    /// source did not [permit](crate::CredentialSource::permits) it, or a host's deprecated
    /// credential-host policy refused it. The origin may be the address the account is
    /// configured with, or one the server led to (a redirect, or a discovery step naming another
    /// host, such as a calendar home on a host of its own); the refused address is not in the
    /// error. Changing the host's policy, or the configured address where that is the one
    /// refused, clears it; no new password or sign-in can.
    NotPermitted,
    /// The credential is in a form the protocol cannot carry: a kind it cannot present (an
    /// administrator acting as another account over HTTP, a password to a token-only API, a
    /// token without the account's username over SASL), or a byte it cannot frame (CR, LF or NUL
    /// in an IMAP `LOGIN`, a token outside visible ASCII, a Basic username holding a colon).
    /// Changing the stored credential clears it; asking again gives the same one.
    Form,
    /// The source answered for another account than the one the adapter's connections sign in
    /// as: a host's mistake (a source answering for the wrong subject, or accounts mixed up).
    Account,
}

/// Why a target refused to store something into a container, where the reason is the target's
/// own state: what a host must change before sending again, which waiting does not.
///
/// One reason per situation, the same on every adapter and for every kind of object (a message
/// into a mailbox, an event into a calendar, a card into an address book), so a host decides
/// once what each means to it; `providers.md` ("Import") has each adapter's mapping. Built with
/// [`ProviderError::refused_by_target`] and read with [`ProviderError::target_refusal`].
///
/// # Examples
///
/// ```
/// use engine_core::error::FailureClass;
/// use engine_provider::{ProviderError, TargetRefusal};
///
/// let refused = ProviderError::refused_by_target(TargetRefusal::StorageFull);
/// assert_eq!(refused.class(), FailureClass::InvalidState);
/// assert_eq!(refused.target_refusal(), Some(TargetRefusal::StorageFull));
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TargetRefusal {
    /// The account's storage is full (IMAP `OVERQUOTA`, JMAP `overQuota` on a store). Freeing or
    /// raising the quota clears it; a rate limit on uploads is a throttle, not this.
    StorageFull,
    /// The container the object names does not exist (a mailbox, a calendar, an address book).
    /// Creating it, or naming the one that does, clears it.
    NoSuchContainer,
    /// The credential may not write into the container (a read-only or shared mailbox, calendar
    /// or address book). Granting the right, or choosing another container, clears it.
    ReadOnlyContainer,
    /// The target will not make a folder of this name: too long, too deep, a character or a
    /// shape its store cannot hold, or a limit the operator set. The adapter's own transport
    /// refuses the names it cannot carry before anything is sent
    /// ([`validate_mailbox_name`](engine_core::mail::validate_mailbox_name)); this is the
    /// server's refusal of a name that was sent. Another name clears it, a retry does not.
    NameRefused,
}

impl TargetRefusal {
    /// The engine's own words for the reason, which a refusal carries as its detail.
    pub(crate) fn detail(self) -> &'static str {
        match self {
            Self::StorageFull => "the target refused: the account's storage is full",
            Self::NoSuchContainer => "the target refused: the container does not exist",
            Self::ReadOnlyContainer => "the target refused: the container may not be written",
            Self::NameRefused => "the target refused: it will not make a folder of that name",
        }
    }
}
