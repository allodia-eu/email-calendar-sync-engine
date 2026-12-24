//! What a failed exchange says about a request that changes something: that the change was not
//! made, or that it may have been.

use engine_provider::{CauseCode, ProviderError, ServerText};

use crate::{error::JmapError, error_cause::problem_code};

impl JmapError {
    /// What this error is as the failure of a submission, of the exchange or of its answer: the
    /// class it always has, except where the message may have been sent
    /// ([`may_have_been_applied`](Self::may_have_been_applied)). That one needs confirming and is
    /// never retried (`ProviderError::needs_confirmation`). A `SetError` is the server's answer
    /// about the message or its submission (`ProviderError::refused_the_message`); a method error
    /// of the same type is about the call.
    pub(crate) fn into_submission_error(self) -> ProviderError {
        if self.may_have_been_applied() {
            let detail = format!("{self}; the message may have been sent");
            return self.carrying(ProviderError::needs_confirmation(detail));
        }
        let of_the_message = matches!(self, Self::Set { .. });
        let error = ProviderError::from(self);
        if of_the_message {
            error.of_refused_message()
        } else {
            error
        }
    }

    /// What this error means as the end of an `Email/import`:
    /// [`Unconfirmed`](Self::Unconfirmed) where the messages may have been stored
    /// ([`may_have_been_applied`](Self::may_have_been_applied)), and itself where they were not.
    #[cfg(feature = "import")]
    pub(crate) fn after_import(self) -> Self {
        if self.may_have_been_applied() {
            Self::Unconfirmed(Box::new(self))
        } else {
            self
        }
    }

    /// What this error means as the end of a `/set` that changes anything else:
    /// [`Unconfirmed`](Self::Unconfirmed) where the change may have been applied
    /// ([`may_have_been_applied`](Self::may_have_been_applied)), and itself where it was not. An
    /// unconfirmed change is never repeated: a repeat would undo whatever was changed since.
    pub(crate) fn after_write(self) -> Self {
        if self.may_have_been_applied() {
            Self::Unconfirmed(Box::new(self))
        } else {
            self
        }
    }

    /// Whether this error, ending a request that changes something, leaves unknown whether the
    /// server carried it out.
    ///
    /// It does when the request may have reached the server and the exchange then failed; on a
    /// status that can follow a request carried out ([`engine_http::may_follow_acceptance`]),
    /// unless its body states that the request was refused; when the answer cannot be read, or
    /// carries no response to the call; and on the method error `serverPartialFail`, which
    /// RFC 8620 §3.6.2 defines as some of the changes having been made (it is not a `SetError`
    /// type). A refusal the answer states (any other method error or `SetError`, any other
    /// status) is the server's own, and nothing was changed.
    pub(crate) fn may_have_been_applied(&self) -> bool {
        match self {
            Self::Transport(err) => err.may_have_been_received(),
            Self::Status { status, body, .. } => {
                engine_http::may_follow_acceptance(*status) && !states_refusal(body)
            }
            Self::Json(_) | Self::Protocol(_) | Self::MissingResponse(_) => true,
            Self::Method { error_type, .. } => error_type == "serverPartialFail",
            Self::Set { .. }
            | Self::Session(_)
            | Self::NoSuchAccount
            | Self::Credential(_)
            | Self::Refused(_)
            | Self::UidHeld(_)
            | Self::Unsettled { .. }
            | Self::NotInTrash(_)
            | Self::Overtaken(_)
            | Self::LeftBehind(_)
            | Self::Unconfirmed(_) => false,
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

/// Whether an error reply's body says the server did not run the request: one of the
/// request-level problem types RFC 8620 §3.6.1 defines, each of which is given before any method
/// call runs. Another type, or none, says nothing about what was done.
fn states_refusal(body: &ServerText) -> bool {
    problem_code(body).is_some_and(|code| code != CauseCode::OTHER)
}

#[cfg(test)]
#[path = "mail_write_outcome_tests.rs"]
mod mail_tests;
