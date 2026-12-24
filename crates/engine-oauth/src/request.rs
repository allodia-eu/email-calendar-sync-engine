//! What a host configures for one issuer, and the authorisation request built from it.

use engine_provider::Secret;
use url::Url;

use crate::{OAuthError, secure_url::secure};

/// The parameters the protocol itself sets. A host adds an issuer's own beside them and never in
/// place of them.
const RESERVED: [&str; 8] = [
    "client_id",
    "response_type",
    "redirect_uri",
    "scope",
    "state",
    "code_challenge",
    "code_challenge_method",
    "resource",
];

/// Where a host's tokens come from, and as which client: everything a refresh needs besides the
/// grant itself.
#[derive(Debug, Clone)]
pub struct TokenEndpoint {
    url: Url,
    client_id: String,
    client_secret: Option<Secret>,
    resource: Option<String>,
    refresh_scope: Option<String>,
}

impl TokenEndpoint {
    /// The token endpoint at `url`, used as the client `client_id`.
    ///
    /// # Errors
    ///
    /// [`OAuthError::Configuration`] if `url` is not an `https` URL (or `http` on loopback).
    pub fn new(url: &str, client_id: impl Into<String>) -> Result<Self, OAuthError> {
        Ok(Self {
            url: secure(url).map_err(OAuthError::Configuration)?,
            client_id: client_id.into(),
            client_secret: None,
            resource: None,
            refresh_scope: None,
        })
    }

    /// Sends `secret` as `client_secret` with every token request.
    ///
    /// For a confidential client, and for the issuers that give an installed app a secret and
    /// refuse its requests without it. PKCE is what protects an installed app's exchange, since
    /// it cannot keep a secret.
    #[must_use]
    pub fn with_client_secret(mut self, secret: Secret) -> Self {
        self.client_secret = Some(secret);
        self
    }

    /// Names `resource` (RFC 8707) as what the token is for, on the authorisation request, the
    /// exchange and every refresh. An issuer of resource-scoped tokens refuses a request without
    /// it, and leaving it off the refresh alone makes a sign-in that works for one hour.
    #[must_use]
    pub fn with_resource(mut self, resource: impl Into<String>) -> Self {
        self.resource = Some(resource.into());
        self
    }

    /// Sends `scope` with every refresh, for an issuer that needs it.
    ///
    /// Left out by default. RFC 6749 §6 reads an absent scope as the original grant's, and refuses
    /// one the grant does not hold: a list that has grown since the person signed in would break
    /// every older grant.
    #[must_use]
    pub fn with_refresh_scope(mut self, scope: impl Into<String>) -> Self {
        self.refresh_scope = Some(scope.into());
        self
    }

    pub(crate) fn url(&self) -> &Url {
        &self.url
    }

    /// The body of a code exchange.
    pub(crate) fn exchange_form(&self, code: &str, redirect_uri: &str, verifier: &str) -> String {
        self.form(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("code_verifier", verifier),
        ])
    }

    /// The body of a refresh.
    pub(crate) fn refresh_form(&self, refresh_token: &Secret) -> String {
        let mut own = vec![
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token.expose()),
        ];
        if let Some(scope) = &self.refresh_scope {
            own.push(("scope", scope));
        }
        self.form(&own)
    }

    fn form(&self, own: &[(&str, &str)]) -> String {
        let mut form = url::form_urlencoded::Serializer::new(String::new());
        form.append_pair("client_id", &self.client_id)
            .extend_pairs(own);
        if let Some(secret) = &self.client_secret {
            form.append_pair("client_secret", secret.expose());
        }
        if let Some(resource) = &self.resource {
            form.append_pair("resource", resource);
        }
        form.finish()
    }
}

/// One issuer as a host signs in to it: its endpoints, the host's registration there, and what to
/// ask for.
#[derive(Debug, Clone)]
pub struct ClientConfig {
    authorization_endpoint: Url,
    token_endpoint: TokenEndpoint,
    redirect_uri: String,
    scopes: Vec<String>,
    further_resources: Vec<String>,
    expected_issuer: Option<String>,
}

impl ClientConfig {
    /// Sign-in at `authorization_endpoint`, with tokens from `token_endpoint`, returning to the
    /// registered `redirect_uri`.
    ///
    /// # Errors
    ///
    /// [`OAuthError::Configuration`] if `authorization_endpoint` is not an `https` URL (or `http`
    /// on loopback).
    pub fn new(
        authorization_endpoint: &str,
        token_endpoint: TokenEndpoint,
        redirect_uri: impl Into<String>,
    ) -> Result<Self, OAuthError> {
        Ok(Self {
            authorization_endpoint: secure(authorization_endpoint)
                .map_err(OAuthError::Configuration)?,
            token_endpoint,
            redirect_uri: redirect_uri.into(),
            scopes: Vec::new(),
            further_resources: Vec::new(),
            expected_issuer: None,
        })
    }

    /// Asks for `scopes`. With none, no `scope` is sent and the issuer grants its default.
    #[must_use]
    pub fn with_scopes<S: Into<String>>(mut self, scopes: impl IntoIterator<Item = S>) -> Self {
        self.scopes = scopes.into_iter().map(Into::into).collect();
        self
    }

    /// Names further resources (RFC 8707) on the **authorisation request** only: the other
    /// endpoints the token will be presented to, each only where something from the issuer's side
    /// vouches for it ([`Discovery::resource_for`](crate::Discovery::resource_for)). The exchange
    /// and every refresh leave them out, which `draft-ietf-mailmaint-oauth-public` §3.5 defines as
    /// a token for every resource authorised.
    #[must_use]
    pub fn with_further_resources(mut self, resources: Vec<String>) -> Self {
        self.further_resources = resources;
        self
    }

    /// Requires the redirect's `iss` (RFC 9207) to name `issuer`: for a server that advertises that
    /// it sends one
    /// ([`issuer_parameter_supported`](crate::AuthServerMetadata::issuer_parameter_supported)).
    /// It is the defence against a mix-up attack, where a malicious server relays the request to
    /// an honest one and the client would post the honest server's code to the attacker.
    #[must_use]
    pub fn with_expected_issuer(mut self, issuer: impl Into<String>) -> Self {
        self.expected_issuer = Some(issuer.into());
        self
    }

    /// The scopes this configuration asks for: the "requested" half of
    /// [`GrantedScopes::from_response`](crate::GrantedScopes::from_response).
    pub fn scopes(&self) -> &[String] {
        &self.scopes
    }

    /// Where the tokens come from: what a stored grant is refreshed with.
    pub fn token_endpoint(&self) -> &TokenEndpoint {
        &self.token_endpoint
    }

    pub(crate) fn redirect_uri(&self) -> &str {
        &self.redirect_uri
    }

    pub(crate) fn expected_issuer(&self) -> Option<&str> {
        self.expected_issuer.as_deref()
    }

    /// The URL to open: an authorisation-code request with the PKCE `challenge` and `state`, and
    /// the issuer's own `parameters` after them.
    pub(crate) fn authorization_url(
        &self,
        state: &str,
        challenge: &str,
        parameters: &[(&str, &str)],
    ) -> Result<String, OAuthError> {
        if let Some((name, _)) = parameters.iter().find(|(name, _)| RESERVED.contains(name)) {
            return Err(OAuthError::Configuration(format!(
                "{name} is set by the protocol"
            )));
        }
        let mut url = self.authorization_endpoint.clone();
        {
            let mut query = url.query_pairs_mut();
            query
                .append_pair("client_id", &self.token_endpoint.client_id)
                .append_pair("response_type", "code")
                .append_pair("redirect_uri", &self.redirect_uri);
            if !self.scopes.is_empty() {
                query.append_pair("scope", &self.scopes.join(" "));
            }
            query
                .append_pair("state", state)
                .append_pair("code_challenge", challenge)
                .append_pair("code_challenge_method", "S256");
            // An issuer may bind the code to the resource, so the request names it as the exchange
            // does.
            let resource = self.token_endpoint.resource.as_ref();
            let further = self
                .further_resources
                .iter()
                .filter(|further| Some(*further) != resource);
            for resource in resource.into_iter().chain(further) {
                query.append_pair("resource", resource);
            }
            query.extend_pairs(parameters);
        }
        Ok(url.into())
    }
}

#[cfg(test)]
#[path = "request_tests.rs"]
mod tests;
