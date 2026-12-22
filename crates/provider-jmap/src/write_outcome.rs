//! What a failed exchange says about a request that changes something: that the change was not
//! made, or that it may have been.

use engine_provider::ProviderError;

use crate::error::JmapError;

impl JmapError {
    /// What this error is as the failure of a submission: the class it always has, except
    /// for an exchange that failed after the request may have reached the server. That one
    /// may have sent the message, so it needs confirming and is never retried
    /// (`ProviderError::needs_confirmation`).
    ///
    /// Two more are the same case. A gateway's `502` or `504` says the server behind it gave
    /// no answer, not that it refused; every other status is the server's own answer. And a
    /// `200` whose body cannot be read is an answer nobody can read.
    pub(crate) fn into_submission_error(self) -> ProviderError {
        let lost = match &self {
            Self::Transport(err) => err.may_have_been_received(),
            Self::Status { status, .. } => engine_http::gateway_without_answer(*status),
            Self::Json(_) | Self::Protocol(_) | Self::MissingResponse(_) => true,
            _ => false,
        };
        if lost {
            let detail = format!("{self}; the message may have been sent");
            self.carrying(ProviderError::needs_confirmation(detail))
        } else {
            self.into()
        }
    }

    /// What this error is as the failure to read a submission's answer, after the server
    /// may have acted on it: a refusal the answer states (a `SetError`, a method error) keeps
    /// its class, and an answer that cannot be read leaves the send ambiguous.
    pub(crate) fn into_answer_error(self) -> ProviderError {
        match &self {
            Self::Set { .. } | Self::Method { .. } => self.into(),
            _ => {
                let detail = format!("{self}; the message may have been sent");
                self.carrying(ProviderError::needs_confirmation(detail))
            }
        }
    }

    /// What this error means as the end of a `/set` that changes a calendar or a contact:
    /// [`Unconfirmed`](Self::Unconfirmed) where the change may have been applied, and itself
    /// where it was not.
    ///
    /// It may have been when the request may have reached the server and the exchange then
    /// failed; when a gateway answered `502` or `504`, which says the server behind it gave
    /// no answer; when the answer cannot be read, or carries no response to the call; and on
    /// the method error `serverPartialFail`, which RFC 8620 §3.6.2 defines as some of the
    /// changes having been made (it is not a `SetError` type). A refusal the answer states (any
    /// other method error or `SetError`, any other status) is the server's own, and the change
    /// was not made.
    pub(crate) fn after_write(self) -> Self {
        let unknown = match &self {
            Self::Transport(err) => err.may_have_been_received(),
            Self::Status { status, .. } => engine_http::gateway_without_answer(*status),
            Self::Json(_) | Self::Protocol(_) | Self::MissingResponse(_) => true,
            Self::Method { error_type, .. } => error_type == "serverPartialFail",
            Self::Set { .. }
            | Self::Session(_)
            | Self::Credential(_)
            | Self::Refused(_)
            | Self::UidHeld(_)
            | Self::Unsettled(_)
            | Self::Unconfirmed(_) => false,
        };
        if unknown {
            Self::Unconfirmed(Box::new(self))
        } else {
            self
        }
    }

    /// A `/set` answer that names `target` in neither of the maps that would say what became
    /// of it (RFC 8620 §5.3 requires one of them), so the change may or may not have been made.
    pub(crate) fn unanswered(target: &str, done: &str, refused: &str) -> Self {
        Self::Unconfirmed(Box::new(Self::protocol(format!(
            "the answer named '{target}' in neither {done} nor {refused}"
        ))))
    }
}
