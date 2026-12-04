//! How a ManageSieve session fails, and the one place that classifies it.
//!
//! A failure below the protocol (the socket, TLS, a malformed answer, a refused sign-in) is the
//! same [`ImapError`] the IMAP session raises, classified the same way. A command the server
//! refused is [`SieveError::Refused`], carrying the command and its response code and nothing
//! the server wrote: ManageSieve's `NO` prose can quote the script (Dovecot's names its line
//! numbers and the commands in it), so it never reaches an error.

use engine_core::error::FailureClass;
use engine_provider::{CredentialFailure, FailureCause, ProviderError, ReplyStatus, TargetRefusal};

use super::response::{Quota, ResponseCode};
use crate::error::ImapError;

/// A ManageSieve failure.
#[derive(Debug, thiserror::Error)]
pub(crate) enum SieveError {
    /// The transport, TLS, sign-in, or a malformed answer, as IMAP classes them.
    #[error(transparent)]
    Imap(#[from] ImapError),
    /// The session ended, past its deadline, after a write had gone out: the script may have been
    /// stored or switched on.
    #[error("the ManageSieve session ended after a write went out; it may have been applied")]
    Unconfirmed,
    /// The service is not offered: its last probe had a definite answer (no `STARTTLS`, not a
    /// ManageSieve server), so the account's providers no longer answer `mail_rules()` or
    /// `vacation()`.
    #[error("the account's ManageSieve endpoint is no ManageSieve service over TLS")]
    NotOffered,
    /// The service is not offered for now: its last probe failed in a way that may pass (the
    /// network, a timeout), or never landed. It is probed again on a later dial.
    #[error("the account's ManageSieve service did not answer its last probe")]
    NotReached,
    /// The server answered `NO` to `command`, with `code` where it gave one.
    #[error("the ManageSieve server refused {command}{}", code_suffix(*.code))]
    Refused {
        /// The command, as the protocol names it.
        command: &'static str,
        /// The response code, where the server gave one.
        code: Option<ResponseCode>,
    },
}

fn code_suffix(code: Option<ResponseCode>) -> String {
    code.map(|code| format!(" ({code})")).unwrap_or_default()
}

/// The result of a ManageSieve operation.
pub(crate) type SieveResult<T> = Result<T, SieveError>;

impl From<std::io::Error> for SieveError {
    fn from(error: std::io::Error) -> Self {
        Self::Imap(ImapError::Io(error))
    }
}

impl From<CredentialFailure> for SieveError {
    fn from(failure: CredentialFailure) -> Self {
        Self::Imap(failure.into())
    }
}

impl SieveError {
    /// Whether the server refused the credential presented, so a replacement may be asked for.
    pub(crate) fn is_sign_in_refusal(&self) -> bool {
        matches!(self, Self::Imap(ImapError::Auth(_)))
    }

    /// The response code of a refused command.
    #[cfg(test)]
    pub(crate) fn code(&self) -> Option<ResponseCode> {
        match self {
            Self::Refused { code, .. } => *code,
            Self::Imap(_) | Self::Unconfirmed | Self::NotOffered | Self::NotReached => None,
        }
    }
}

impl SieveError {
    /// What the server answered, as `NO` and the response code it named (a quota as `QUOTA` and
    /// its kind), and nothing it wrote in prose. An IMAP-level failure says what it says.
    pub(crate) fn cause(&self) -> Option<FailureCause> {
        match self {
            Self::Imap(error) => error.cause(),
            Self::Refused { code, .. } => {
                let cause = FailureCause::reply(ReplyStatus::No);
                Some(match code {
                    None => cause,
                    Some(ResponseCode::Quota(quota)) => {
                        cause.with_code("QUOTA").with_qualifier(match quota {
                            Quota::Unspecified => "UNSPECIFIED",
                            Quota::MaxScripts => "MAXSCRIPTS",
                            Quota::MaxSize => "MAXSIZE",
                        })
                    }
                    Some(ResponseCode::Other) => cause.with_other_code(),
                    Some(code) => cause.with_code(&code.to_string()),
                })
            }
            Self::Unconfirmed | Self::NotOffered | Self::NotReached => None,
        }
    }

    /// `error` with this error as its source and what the server answered as its cause.
    pub(crate) fn carrying(self, error: ProviderError) -> ProviderError {
        error.with_cause(self.cause()).with_source(self)
    }
}

impl From<SieveError> for ProviderError {
    /// A refusal is classed by its code (RFC 5804 §1.3): `TRYLATER` may pass if asked again; a
    /// quota on the number of scripts or the account's space is the target's own state, which
    /// waiting does not clear (`StorageFull`); anything else is the account's state refusing
    /// this command (`InvalidState`). A `QUOTA/MAXSIZE` on a script being stored is the
    /// script's size, which the rules write classes itself before this. A service found to be no
    /// ManageSieve service is [`item_unavailable`](ProviderError::item_unavailable): nothing was
    /// dialled, and asking again changes nothing until a later probe finds one there. One whose
    /// probe got no answer is `Retryable`, as the probe was.
    fn from(error: SieveError) -> Self {
        let (command, code) = match error {
            SieveError::Imap(error) => return error.into(),
            SieveError::Unconfirmed => {
                let detail = error.to_string();
                return error.carrying(ProviderError::needs_confirmation(detail));
            }
            // Nothing was dialled: the capability the caller reached is gone, as the accessors
            // now say, until a later probe finds it again.
            SieveError::NotOffered => {
                let detail = error.to_string();
                return error.carrying(ProviderError::item_unavailable(detail));
            }
            SieveError::NotReached => {
                let detail = error.to_string();
                return error.carrying(ProviderError::retryable(detail));
            }
            SieveError::Refused { command, code } => (command, code),
        };
        match code {
            // The script was listed a moment ago and is gone: another client removed it in
            // between. Read again, as after any stale read.
            Some(ResponseCode::Nonexistent) if command == "GETSCRIPT" => error.carrying(
                ProviderError::conflict("a Sieve script was removed while it was read; read again"),
            ),
            Some(ResponseCode::Quota(Quota::Unspecified | Quota::MaxScripts)) => {
                error.carrying(ProviderError::refused_by_target(TargetRefusal::StorageFull))
            }
            Some(ResponseCode::TryLater) => {
                let detail = error.to_string();
                error.carrying(ProviderError::new(FailureClass::Retryable, detail))
            }
            _ => {
                let detail = error.to_string();
                error.carrying(ProviderError::new(FailureClass::InvalidState, detail))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_names_its_command_and_code_and_nothing_else() {
        let refused = SieveError::Refused {
            command: "GETSCRIPT",
            code: Some(ResponseCode::Nonexistent),
        };
        assert_eq!(
            refused.to_string(),
            "the ManageSieve server refused GETSCRIPT (NONEXISTENT)"
        );
        let bare = SieveError::Refused {
            command: "PUTSCRIPT",
            code: None,
        };
        assert_eq!(bare.to_string(), "the ManageSieve server refused PUTSCRIPT");
    }

    #[test]
    fn a_refusal_is_classed_by_its_code() {
        let class = |code| {
            ProviderError::from(SieveError::Refused {
                command: "PUTSCRIPT",
                code,
            })
        };
        assert_eq!(
            class(Some(ResponseCode::TryLater)).class(),
            FailureClass::Retryable
        );
        assert_eq!(class(None).class(), FailureClass::InvalidState);
        assert_eq!(
            class(Some(ResponseCode::Active)).class(),
            FailureClass::InvalidState
        );
        for quota in [Quota::Unspecified, Quota::MaxScripts] {
            assert_eq!(
                class(Some(ResponseCode::Quota(quota))).target_refusal(),
                Some(TargetRefusal::StorageFull)
            );
        }
        assert_eq!(
            class(Some(ResponseCode::Quota(Quota::MaxSize))).target_refusal(),
            None,
            "a script too large is the script's fault, not the account's state"
        );
    }

    #[test]
    fn a_service_not_offered_is_told_apart_from_a_server_that_did_not_answer() {
        let gone = ProviderError::from(SieveError::NotOffered);
        assert_eq!(gone.class(), FailureClass::Permanent);
        assert!(gone.is_item_unavailable());
        let unreached = ProviderError::from(SieveError::NotReached);
        assert_eq!(unreached.class(), FailureClass::Retryable);
        assert!(!unreached.is_item_unavailable());
        let timed_out = ProviderError::from(SieveError::from(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "x",
        )));
        assert_eq!(timed_out.class(), FailureClass::Retryable);
        assert!(!timed_out.is_item_unavailable());
    }

    #[test]
    fn only_a_refused_credential_asks_for_another() {
        assert!(SieveError::Imap(ImapError::auth("refused")).is_sign_in_refusal());
        assert!(!SieveError::Imap(ImapError::bye("closing")).is_sign_in_refusal());
        assert!(
            !SieveError::Refused {
                command: "AUTHENTICATE",
                code: Some(ResponseCode::TryLater)
            }
            .is_sign_in_refusal()
        );
    }
}
