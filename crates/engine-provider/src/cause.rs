//! What a server's refusal said, in words that can be logged: [`FailureCause`].
//!
//! The [class](crate::ProviderError::class) says what to do; the cause says what the server
//! answered, as a transport status and a machine code, so an operator or support can tell a
//! Graph `403 ErrorAccessDenied` from a `403 ErrorImpersonateUserDenied` without the server's
//! prose. It never holds server text: a code is a short token of a fixed shape
//! ([`CauseCode`]), and a status is a number or one of the three reply words.

use core::fmt;

/// The longest code kept, in bytes.
const MAX_CODE_LEN: usize = 64;

/// A machine code a server gave for a refusal: Graph's `error.code`, a JMAP error `type`, a DAV
/// precondition, an IMAP response code.
///
/// Only a token of one of two shapes exists. [`new`](Self::new) takes ASCII letters, digits and
/// `_ . : -`, starting with a letter, at most 64 bytes. [`enhanced`](Self::enhanced) takes an
/// RFC 3463 enhanced status code (`5.7.8`), which starts with a digit and so cannot pass the
/// first; it is its own checked shape (a class digit, then two numbers of up to three digits),
/// so the leading-letter rule stays whole. Anything else (a space, `@`, `/`, `<`, a control byte,
/// non-ASCII, a longer string) is not a code and is refused, so prose a server echoes (a
/// subject, an address, a name) cannot become one.
///
/// What this does not stop: a server may still choose which well-formed token it sends, up to
/// 64 bytes. It cannot echo a subject, an address or text with spaces, but a single-word token
/// could pass where the vocabulary is open (Graph, Google, JMAP). Real servers send fixed
/// identifiers there; where a protocol has a closed registry (IMAP and ManageSieve response
/// codes, DAV preconditions) the adapter maps an unknown value to [`OTHER`](Self::OTHER)
/// instead of passing it on.
///
/// # Examples
///
/// ```
/// use engine_provider::CauseCode;
///
/// assert_eq!(
///     CauseCode::new("ErrorItemNotFound").unwrap().as_str(),
///     "ErrorItemNotFound"
/// );
/// assert!(CauseCode::new("alice@example.com").is_none());
/// assert!(CauseCode::new("a subject line").is_none());
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CauseCode(Box<str>);

impl CauseCode {
    /// The code for a value a closed registry does not list: the server named a reason this
    /// engine does not know, which is not the same as naming none.
    pub const OTHER: &'static str = "other";

    /// An RFC 3463 enhanced status code such as `5.7.8`, or `None` where `text` is not one:
    /// a class of `2`, `4` or `5`, then two numbers of one to three digits.
    #[must_use]
    pub fn enhanced(text: &str) -> Option<Self> {
        let mut parts = text.split('.');
        let class = parts.next()?;
        let numbers: Vec<&str> = parts.collect();
        let number =
            |part: &&str| (1..=3).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_digit());
        let shaped =
            matches!(class, "2" | "4" | "5") && numbers.len() == 2 && numbers.iter().all(number);
        shaped.then(|| Self(text.into()))
    }

    /// The code, or `None` where `text` is not of the shape a code has.
    #[must_use]
    pub fn new(text: &str) -> Option<Self> {
        let mut bytes = text.bytes();
        let shaped = bytes.next().is_some_and(|b| b.is_ascii_alphabetic())
            && text.len() <= MAX_CODE_LEN
            && bytes.all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b));
        shaped.then(|| Self(text.into()))
    }

    /// The code.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for CauseCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// How a line-protocol server completed a command it refused: IMAP and ManageSieve share the
/// words.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ReplyStatus {
    /// `NO`: the server declined the command.
    No,
    /// `BAD`: the server did not accept the command as sent.
    Bad,
    /// `BYE`: the server ended the session.
    Bye,
}

impl fmt::Display for ReplyStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::No => "NO",
            Self::Bad => "BAD",
            Self::Bye => "BYE",
        })
    }
}

/// The status of the answer a failure came with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CauseStatus {
    /// An HTTP status (Graph, Google, JMAP, CalDAV, CardDAV).
    Http(u16),
    /// A line-protocol completion (IMAP, ManageSieve).
    Reply(ReplyStatus),
    /// An SMTP reply's basic code (`550`).
    Smtp(u16),
}

impl fmt::Display for CauseStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Http(status) => write!(f, "HTTP {status}"),
            Self::Reply(status) => status.fmt(f),
            Self::Smtp(status) => write!(f, "SMTP {status}"),
        }
    }
}

/// What a server answered when it refused, with nothing it wrote in prose: a status, and the
/// machine code and qualifier where it gave one. Read with
/// [`ProviderError::cause`](crate::ProviderError::cause); safe to log and to show.
///
/// The code and qualifier are [`CauseCode`]s, so they hold no free text (its docs state what
/// that does and does not rule out), and where a protocol has a closed set of codes the adapter
/// maps an unknown one to `other`.
///
/// # Examples
///
/// ```
/// use engine_provider::FailureCause;
///
/// let cause = FailureCause::http(400)
///     .with_code("limit")
///     .with_qualifier("maxSizeRequest");
/// assert_eq!(cause.to_string(), "HTTP 400 limit maxSizeRequest");
///
/// // Prose is not a code, and is dropped.
/// assert_eq!(
///     FailureCause::http(404)
///         .with_code("no such folder: Payroll")
///         .code(),
///     None
/// );
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct FailureCause {
    status: CauseStatus,
    code: Option<CauseCode>,
    qualifier: Option<CauseCode>,
}

impl FailureCause {
    /// A cause with only `status`.
    #[must_use]
    pub fn new(status: CauseStatus) -> Self {
        Self {
            status,
            code: None,
            qualifier: None,
        }
    }

    /// A cause with only an HTTP status.
    #[must_use]
    pub fn http(status: u16) -> Self {
        Self::new(CauseStatus::Http(status))
    }

    /// A cause with only a line-protocol status.
    #[must_use]
    pub fn reply(status: ReplyStatus) -> Self {
        Self::new(CauseStatus::Reply(status))
    }

    /// A cause with only an SMTP reply code.
    #[must_use]
    pub fn smtp(status: u16) -> Self {
        Self::new(CauseStatus::Smtp(status))
    }

    /// This cause with the code [`CauseCode::OTHER`]: the server named a reason a closed
    /// registry does not list.
    #[must_use]
    pub fn with_other_code(self) -> Self {
        self.with_code(CauseCode::OTHER)
    }

    /// This cause with the RFC 3463 enhanced status code `code`, unless it is not one
    /// ([`CauseCode::enhanced`]).
    #[must_use]
    pub fn with_enhanced_code(self, code: &str) -> Self {
        Self {
            code: CauseCode::enhanced(code).or(self.code),
            ..self
        }
    }

    /// This cause with `code`, unless it is not of a code's shape ([`CauseCode::new`]), which
    /// leaves an earlier code as it was.
    #[must_use]
    pub fn with_code(self, code: &str) -> Self {
        Self {
            code: CauseCode::new(code).or(self.code),
            ..self
        }
    }

    /// This cause with `qualifier`, which narrows the code (JMAP's `limit` names which limit),
    /// unless it is not of a code's shape.
    #[must_use]
    pub fn with_qualifier(self, qualifier: &str) -> Self {
        Self {
            qualifier: CauseCode::new(qualifier).or(self.qualifier),
            ..self
        }
    }

    /// The status of the answer.
    #[must_use]
    pub fn status(&self) -> CauseStatus {
        self.status
    }

    /// The machine code the server gave, where it gave one of a code's shape.
    #[must_use]
    pub fn code(&self) -> Option<&CauseCode> {
        self.code.as_ref()
    }

    /// What narrows the code, where the protocol has such a thing.
    #[must_use]
    pub fn qualifier(&self) -> Option<&CauseCode> {
        self.qualifier.as_ref()
    }
}

impl fmt::Display for FailureCause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.status.fmt(f)?;
        for part in [&self.code, &self.qualifier].into_iter().flatten() {
            write!(f, " {part}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "cause_tests.rs"]
mod tests;
