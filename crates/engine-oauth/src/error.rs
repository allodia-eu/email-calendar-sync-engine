//! What can go wrong between opening a sign-in and holding its tokens, and what an issuer says
//! when it answers with an error.

use crate::DiscoveryError;

/// A failure of the sign-in half of the flow: building the request, reading the redirect,
/// exchanging the code.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum OAuthError {
    /// The host's own configuration cannot be used: a URL that is not one or is not `https`, or an
    /// extra request parameter that would replace one of the protocol's.
    #[error("oauth configuration: {0}")]
    Configuration(String),
    /// The connection to the token endpoint did not come up, so no request was sent.
    #[error("oauth endpoint unreachable: {0}")]
    Unreachable(String),
    /// The request was sent and no readable answer came. The issuer may have processed it.
    #[error("oauth request without an answer: {0}")]
    NoAnswer(String),
    /// The issuer answered with an error.
    #[error("oauth endpoint error: {0}")]
    Endpoint(IssuerError),
    /// The redirect was malformed or forged: unparseable, missing its `state` or `code`, naming a
    /// parameter twice, or naming another issuer.
    #[error("oauth callback: {0}")]
    Callback(String),
    /// The redirect echoed a `state` other than the one issued: it answers another authorisation
    /// request, so its code is never exchanged.
    ///
    /// Its own variant because it has an innocent cause a person can act on as well as a hostile
    /// one (RFC 6749 §10.12): a provider whose login page returns, after the sign-in, to an older
    /// request the same browser left unfinished. Signing in again then goes straight through.
    #[error("oauth callback: state mismatch (another authorisation request, or a forged one)")]
    StateMismatch,
    /// Finding the authorisation server failed.
    #[error(transparent)]
    Discovery(#[from] DiscoveryError),
}

/// An issuer's own error (RFC 6749 §4.1.2.1 and §5.2), or the bare status of an answer that held
/// none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssuerError {
    code: String,
    description: Option<String>,
    temporary: bool,
}

/// How much of an issuer's description is kept: enough for a sentence to show a person.
const DESCRIPTION: usize = 500;

/// The errors a refresh is answered with once only the person can bring a token: RFC 6749 §5.2's
/// refused grant, and OpenID Connect Core §3.1.2.6's.
const NEEDS_THE_PERSON: [&str; 4] = [
    "invalid_grant",
    "interaction_required",
    "consent_required",
    "login_required",
];

impl IssuerError {
    pub(crate) fn new(code: &str, description: Option<&str>, temporary: bool) -> Self {
        Self {
            code: code.to_owned(),
            description: description.map(|text| text.chars().take(DESCRIPTION).collect()),
            temporary,
        }
    }

    /// The machine-readable error, such as `invalid_grant`, or `http 403` for an answer without
    /// one.
    pub fn code(&self) -> &str {
        &self.code
    }

    /// The issuer's own words, shortened, where it gave any.
    pub fn description(&self) -> Option<&str> {
        self.description.as_deref()
    }

    /// Whether the issuer itself says the error passes (`temporary` in the answer).
    pub fn is_temporary(&self) -> bool {
        self.temporary
    }

    /// Whether this refuses the grant, as opposed to the request, the client or the moment. One
    /// refusal is no proof that a grant is gone: an issuer can refuse a token and take it later.
    pub fn refuses_the_grant(&self) -> bool {
        !self.temporary && NEEDS_THE_PERSON.contains(&self.code.as_str())
    }
}

impl core::fmt::Display for IssuerError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(&self.code)?;
        if self.temporary {
            f.write_str(" (temporary)")?;
        }
        match &self.description {
            Some(description) => write!(f, ": {description}"),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::IssuerError;

    #[test]
    fn only_a_lasting_refusal_of_the_grant_refuses_the_grant() {
        for (code, temporary, refuses) in [
            ("invalid_grant", false, true),
            ("invalid_grant", true, false),
            ("interaction_required", false, true),
            ("consent_required", false, true),
            ("login_required", false, true),
            ("interaction_required", true, false),
            // A configuration fault says nothing about the grant: signing somebody out over a typo
            // in a client id would cost them a sign-in that works.
            ("invalid_client", false, false),
            ("invalid_scope", false, false),
            ("http 403", false, false),
        ] {
            let error = IssuerError::new(code, None, temporary);
            assert_eq!(error.refuses_the_grant(), refuses, "{error}");
        }
    }

    #[test]
    fn an_error_reads_as_its_code_and_the_issuers_words() {
        let error = IssuerError::new("invalid_grant", Some("expired"), true);
        assert_eq!(error.to_string(), "invalid_grant (temporary): expired");
        assert_eq!(IssuerError::new("x", None, false).to_string(), "x");
        let long = IssuerError::new("x", Some(&"é".repeat(2000)), false);
        assert_eq!(long.description().unwrap().chars().count(), 500);
    }
}
