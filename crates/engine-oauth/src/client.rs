//! The sign-in: a request to open in a browser, and the tokens for the redirect that answers it.

use engine_provider::Secret;

use crate::{
    ClientConfig, OAuthError, Pkce, Timestamp, TokenClient, TokenSet, http::Posted, parse_callback,
    random_state, token::Answer,
};

/// Signs in at one issuer.
///
/// Neither half waits for the person. [`begin`](Self::begin) returns at once; the host opens the
/// URL, receives the redirect its own way, and passes the raw callback URL to
/// [`complete`](Self::complete).
#[derive(Debug, Clone)]
pub struct SignIn {
    config: ClientConfig,
    client: TokenClient,
}

/// A sign-in that has begun: the URL to open, and what to keep until its redirect comes back.
///
/// It answers one redirect. A host that keeps it outside its own memory (a web server between two
/// requests) keeps the state and the verifier sealed, for a short while, bound to the browser that
/// began, and deletes them when the redirect comes, whatever it says.
#[derive(Clone)]
pub struct PendingSignIn {
    authorization_url: String,
    state: Secret,
    pkce: Pkce,
}

impl core::fmt::Debug for PendingSignIn {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        // The URL carries the state, and an address where the host gave a hint.
        f.write_str("PendingSignIn(..)")
    }
}

impl PendingSignIn {
    /// Rebuilds a pending sign-in from its `state` and PKCE `verifier`, for
    /// [`SignIn::complete`]. Its URL has been opened, and is empty.
    pub fn from_stored(state: impl Into<String>, verifier: impl Into<String>) -> Self {
        Self {
            authorization_url: String::new(),
            state: Secret::new(state),
            pkce: Pkce::from_verifier(verifier),
        }
    }

    /// The URL to open in the person's browser.
    pub fn authorization_url(&self) -> &str {
        &self.authorization_url
    }

    /// The `state` the redirect must echo.
    pub fn state(&self) -> &Secret {
        &self.state
    }

    /// The PKCE pair, whose verifier goes with the exchange.
    pub fn pkce(&self) -> &Pkce {
        &self.pkce
    }
}

impl SignIn {
    /// Sign-in as `config` says, with token requests made by `client`.
    pub fn new(config: ClientConfig, client: TokenClient) -> Self {
        Self { config, client }
    }

    /// Begins a sign-in: a fresh PKCE pair and `state`, and the URL that carries them.
    ///
    /// `parameters` are added to the URL as they are: a `login_hint` for a known address, and
    /// whatever else this issuer documents (`prompt`, `access_type`, `nonce`). None of them is
    /// sent unless a host names it, since a server may refuse a parameter it does not know.
    ///
    /// # Errors
    ///
    /// [`OAuthError::Configuration`] if `parameters` holds one the protocol sets itself.
    pub fn begin(&self, parameters: &[(&str, &str)]) -> Result<PendingSignIn, OAuthError> {
        let pkce = Pkce::generate();
        let state = random_state();
        let authorization_url =
            self.config
                .authorization_url(&state, pkce.challenge(), parameters)?;
        Ok(PendingSignIn {
            authorization_url,
            state: Secret::new(state),
            pkce,
        })
    }

    /// Completes `pending` from the raw redirect `callback_url`: checks its `state`, and its `iss`
    /// where the configuration expects one, then exchanges the code. `now` dates the tokens.
    ///
    /// The exchange is made once. A code is good for one use, so what failed is not repeated: the
    /// person signs in again.
    ///
    /// # Errors
    ///
    /// As [`parse_callback`] for a redirect that does not answer this sign-in;
    /// [`OAuthError::Endpoint`] if the issuer refuses the exchange; and
    /// [`OAuthError::Unreachable`] or [`OAuthError::NoAnswer`] if it did not answer.
    pub async fn complete(
        &self,
        pending: &PendingSignIn,
        callback_url: &str,
        now: Timestamp,
    ) -> Result<TokenSet, OAuthError> {
        let code = parse_callback(
            pending.state.expose(),
            self.config.expected_issuer(),
            callback_url,
        )?;
        let endpoint = self.config.token_endpoint();
        let form =
            endpoint.exchange_form(&code, self.config.redirect_uri(), pending.pkce.verifier());
        let nothing_to_store = Box::pin(async { true });
        match self
            .client
            .post(endpoint.url(), form, nothing_to_store)
            .await
        {
            Posted::Reply(reply) => Answer::read(&reply, now).into_tokens(),
            Posted::Unreachable(why) => Err(OAuthError::Unreachable(why)),
            Posted::NoAnswer(why) => Err(OAuthError::NoAnswer(why)),
            Posted::Withheld => Err(OAuthError::Unreachable("not sent".to_owned())),
        }
    }
}

#[cfg(test)]
#[path = "client_tests.rs"]
mod tests;
