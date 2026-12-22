//! What a failed exchange says about a request that changes something: that the change was not
//! made, or that it may have been.

use engine_provider::ProviderError;
use serde_json::Value;

use crate::error::GraphError;

impl GraphError {
    /// What this error is as the failure of a submission: the class it always has, except
    /// where the message may have been sent
    /// ([`may_have_been_applied`](Self::may_have_been_applied)). That one needs confirming and is
    /// never retried (`ProviderError::needs_confirmation`).
    pub(crate) fn into_submission_error(self) -> ProviderError {
        let unknown = self.may_have_been_applied();
        self.confirming(unknown, "the message may have been sent")
    }

    /// What this error is as the failure of any other write: the class it always has, which means
    /// the write was not applied, except where it may have been
    /// ([`may_have_been_applied`](Self::may_have_been_applied)). That one is never repeated: a
    /// repeat would undo whatever was changed since.
    pub(crate) fn into_write_error(self) -> ProviderError {
        let unknown = self.may_have_been_applied();
        self.confirming(unknown, "the change may have been applied")
    }

    /// Whether this error, ending a request that changes something, leaves unknown whether the
    /// server carried it out: the exchange failed after the request may have reached the server,
    /// the status can follow a request carried out ([`engine_http::may_follow_acceptance`]), or a
    /// success arrived whose body cannot be read. Any other status is a refusal, and a connect or
    /// handshake that never completed sent nothing.
    ///
    /// No error code is read: Exchange has been reported to deliver a message it answered
    /// `ApplicationThrottled` for, so under a server error a code says what went wrong and not
    /// what was done by then.
    pub(crate) fn may_have_been_applied(&self) -> bool {
        match self {
            Self::Transport(err) => err.may_have_been_received(),
            Self::Status { status, .. } => engine_http::may_follow_acceptance(*status),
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
        Self::readable(result).map_err(Self::into_write_error)
    }

    /// A write's answer with a success whose body does not read taken as done, with no body: the
    /// status already says the write was done. Failures stay as they are, for a caller that
    /// classifies them itself.
    pub(crate) fn readable(result: Result<Option<Value>, Self>) -> Result<Option<Value>, Self> {
        match result {
            // The transport makes this only from a success's body.
            Err(Self::Json(_)) => Ok(None),
            other => other,
        }
    }

    /// Whether Graph answered that the item itself is not there: `404 ErrorItemNotFound`, and no
    /// other `404`. One can also say that the mailbox cannot be opened
    /// (`MailboxNotEnabledForRESTAPI`, `ErrorInvalidUser`: `crate::shared`), which says nothing
    /// about the item, so a delete that took it for done would report a deletion nobody made.
    pub(crate) fn says_item_gone(&self) -> bool {
        matches!(self, Self::Status { status: 404, code: Some(code), .. }
            if code == "ErrorItemNotFound")
    }

    /// Whether Graph answered with any `404`, whatever it names: for a read, and for removing what
    /// the same call has just listed, where the mailbox is known to open.
    pub(crate) fn is_not_found(&self) -> bool {
        matches!(self, Self::Status { status: 404, .. })
    }

    /// This error as it always is, or where `unknown`, as one that needs confirming.
    fn confirming(self, unknown: bool, outcome: &str) -> ProviderError {
        if unknown {
            let detail = format!("{self}; {outcome}");
            self.carrying(ProviderError::needs_confirmation(detail))
        } else {
            self.into()
        }
    }
}

/// A write the server said it performed, in an answer that does not say
/// what it performed: a success with no body, or one missing the identity the caller needs.
/// The write may have been applied, so it needs confirming
/// (`ProviderError::needs_confirmation`).
pub(crate) fn unread_answer(detail: &str) -> ProviderError {
    ProviderError::needs_confirmation(format!("{detail}; the change may have been applied"))
}
