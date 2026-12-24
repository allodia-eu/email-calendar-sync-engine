//! What an IMAP, ManageSieve or SMTP refusal says that can be shown: the reply's status and the
//! response code it names, and none of its text.
//!
//! A completion's text is the server's prose and can echo a mailbox name, an address or a
//! script's lines. [`ServerReply`] keeps what the protocol defines instead: the status word, the
//! response code where it is one of the registered ones (`[CANNOT]`, `[OVERQUOTA]`), and for SMTP
//! the reply code and its RFC 3463 enhanced status code. A code outside the registry reads as
//! `other`. Its own file for the 500-line limit, beside `error.rs`.

use core::fmt;

use engine_provider::{CauseCode, FailureCause, ReplyStatus};

use crate::error::ImapError;

/// The response codes IMAP registers (RFC 3501, 4315, 4551, 5162, 5530, 9208, 9738 and the IANA
/// registry's others). One outside it reads as `other`.
const RESPONSE_CODES: &[&str] = &[
    "ALERT",
    "ALREADYEXISTS",
    "ANNOTATE",
    "AUTHENTICATIONFAILED",
    "AUTHORIZATIONFAILED",
    "BADCHARSET",
    "BADCOMPARATOR",
    "BADEVENT",
    "BADURL",
    "CANNOT",
    "CAPABILITY",
    "CLIENTBUG",
    "CLOSED",
    "COMPRESSIONACTIVE",
    "CONTACTADMIN",
    "CORRUPTION",
    "COPYUID",
    "EXPIRED",
    "EXPUNGEISSUED",
    "HASCHILDREN",
    "HIGHESTMODSEQ",
    "INPROGRESS",
    "INUSE",
    "LIMIT",
    "MAXCONVERTMESSAGES",
    "MAXCONVERTPARTS",
    "MESSAGELIMIT",
    "METADATA",
    "MODIFIED",
    "NOMODSEQ",
    "NONEXISTENT",
    "NOPERM",
    "NOTIFICATIONOVERFLOW",
    "NOTSAVED",
    "NOUPDATE",
    "OVERQUOTA",
    "PARSE",
    "PERMANENTFLAGS",
    "PRIVACYREQUIRED",
    "READ-ONLY",
    "READ-WRITE",
    "REFERRAL",
    "SERVERBUG",
    "TEMPFAIL",
    "TOOBIG",
    "TRYCREATE",
    "UIDNEXT",
    "UIDNOTSTICKY",
    "UIDREQUIRED",
    "UIDVALIDITY",
    "UNAVAILABLE",
    "UNKNOWN-CTE",
    "UNSEEN",
    "URLMECH",
    "USEATTR",
    "WEBALERT",
];

/// What a refusal's reply said, without its text: the status, the registered response code, and
/// for SMTP the reply code and enhanced status code. A code outside the registry reads as `other`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerReply {
    /// The engine's own words for the refusal, where it has some to add.
    words: String,
    /// The status and code the server gave.
    cause: Option<FailureCause>,
    /// The leading response code as the server wrote it (upper case), where it is of a code's
    /// shape: what the adapter's own decisions read (`[LIMIT]` on a sign-in, `[CANNOT]` on a
    /// `CREATE`). Never shown.
    lead: Option<String>,
}

impl ServerReply {
    /// The engine's own words, with no answer behind them.
    pub(crate) fn words(words: impl Into<String>) -> Self {
        Self {
            words: words.into(),
            cause: None,
            lead: None,
        }
    }

    /// A tagged completion or `BYE` with `status`, whose text is `detail`: `[CODE ...] prose`.
    /// The prose is not kept. How a caller builds a reply as the adapter reads one, in a test.
    #[must_use]
    pub fn completion(status: ReplyStatus, detail: &str) -> Self {
        let atom = detail
            .strip_prefix('[')
            .and_then(|rest| rest.split_once(']'))
            .and_then(|(inside, _)| inside.split_whitespace().next())
            .map(str::to_ascii_uppercase);
        let atom = atom.filter(|atom| CauseCode::new(atom).is_some());
        let cause = FailureCause::reply(status);
        let cause = match atom.as_deref() {
            Some(atom) if RESPONSE_CODES.contains(&atom) => cause.with_code(atom),
            Some(_) => cause.with_other_code(),
            None => cause,
        };
        // Only a registered code is kept as the lead: it shows in `Debug`.
        let lead = atom.filter(|atom| RESPONSE_CODES.contains(&atom.as_str()));
        Self {
            words: String::new(),
            cause: Some(cause),
            lead,
        }
    }

    /// This reply, worded as the engine words it beside what the server answered.
    pub(crate) fn worded(self, words: impl Into<String>) -> Self {
        Self {
            words: words.into(),
            ..self
        }
    }

    /// An SMTP reply of `code` whose text is `text`: the code, and the RFC 3463 enhanced status
    /// code (`5.7.8`) where the text opens with one. The rest of the text is not kept.
    pub(crate) fn smtp(code: u16, text: &str) -> Self {
        let cause = FailureCause::smtp(code);
        let enhanced = text.split_whitespace().next().unwrap_or_default();
        Self {
            words: String::new(),
            cause: Some(cause.with_enhanced_code(enhanced)),
            lead: None,
        }
    }

    /// This reply with `qualifier`, a token narrowing its code (an OAuth error status), where
    /// there is one.
    pub(crate) fn with_qualifier(self, qualifier: Option<&str>) -> Self {
        let Some(qualifier) = qualifier else {
            return self;
        };
        Self {
            cause: self.cause.map(|cause| cause.with_qualifier(qualifier)),
            ..self
        }
    }

    /// Whether the reply opens with the response code `code` (case does not matter).
    pub(crate) fn opens_with(&self, code: &str) -> bool {
        self.lead
            .as_deref()
            .is_some_and(|lead| lead.eq_ignore_ascii_case(code))
    }

    /// What the server answered.
    pub(crate) fn cause(&self) -> Option<&FailureCause> {
        self.cause.as_ref()
    }
}

impl fmt::Display for ServerReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.words.is_empty(), &self.cause) {
            (true, Some(cause)) => write!(f, "{cause}"),
            (true, None) => f.write_str("no detail"),
            (false, Some(cause)) => write!(f, "{} ({cause})", self.words),
            (false, None) => f.write_str(&self.words),
        }
    }
}

impl From<&str> for ServerReply {
    fn from(words: &str) -> Self {
        Self::words(words)
    }
}

impl From<String> for ServerReply {
    fn from(words: String) -> Self {
        Self::words(words)
    }
}

/// How a line the server sent, and the engine did not expect, is named in an error: by its
/// length, since even one word of it is the server's to choose.
pub(crate) fn echoed(text: &str) -> String {
    format!("<{} bytes>", text.len())
}

impl ImapError {
    /// What the server answered, as a status and a response code (or, for SMTP, a reply code and
    /// its enhanced status code) and nothing it wrote in prose; `None` where no answer is behind
    /// the error. The one reading of an IMAP, ManageSieve or SMTP refusal for a host.
    #[must_use]
    pub fn cause(&self) -> Option<FailureCause> {
        match self {
            Self::Auth(reply)
            | Self::AuthUnsupported(reply)
            | Self::RateLimited(reply)
            | Self::No(reply)
            | Self::Bad(reply)
            | Self::Bye(reply) => reply.cause().cloned(),
            Self::Credential(source) => source.cause().cloned(),
            Self::Unanswered(lost) => lost.cause(),
            _ => None,
        }
    }

    /// `error` with this error as its source and what the server answered as its cause: the one
    /// way an adapter turns an IMAP error into the engine's.
    pub(crate) fn carrying(
        self,
        error: engine_provider::ProviderError,
    ) -> engine_provider::ProviderError {
        error.with_cause(self.cause()).with_source(self)
    }
}

#[cfg(test)]
#[path = "error_cause_tests.rs"]
mod tests;
