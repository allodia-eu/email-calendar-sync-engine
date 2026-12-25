//! Discovering a protected resource's OAuth authorisation server from the standards, so a host can
//! offer "sign in with your provider" for a server it has never heard of.
//!
//! Three RFCs, run in order, none of them provider-specific:
//!
//! 1. **RFC 9728, Protected Resource Metadata.** An unauthenticated request to the resource (for
//!    JMAP, the session URL) is answered `401` with `WWW-Authenticate: Bearer
//!    resource_metadata="…"`. That document names the resource's `authorization_servers`. When the
//!    challenge omits the pointer, the well-known location the RFC defines for the resource URL is
//!    asked instead.
//! 2. **RFC 8414, Authorization Server Metadata.** The issuer's
//!    `/.well-known/oauth-authorization-server` (with the OpenID Connect
//!    `/.well-known/openid-configuration` as the documented fallback) names the endpoints, the
//!    supported PKCE methods and the scopes on offer.
//! 3. **RFC 7591, Dynamic Client Registration** ([`Discovery::register`]), when the metadata
//!    advertises a `registration_endpoint`.
//!
//! # What this refuses to do
//!
//! Discovery decides which host a person's credentials are sent to, so it is strict and fails
//! closed. Every hop must be **HTTPS**, and only the opening request follows a redirect, within its
//! own origin (`resource_probe`); the metadata's `issuer` must match the issuer that was asked
//! (RFC 8414 §3.3, which stops a compromised resource pointing at an attacker's token endpoint);
//! and the server must advertise **S256** PKCE, without which a public client's code exchange is
//! unprotected. A host treats *any* [`DiscoveryError`] as "this server offers no sign-in that can
//! be discovered" and asks for a password or an app token instead.

use engine_http::UserAgent;
use engine_tls::TlsClientConfig;
use serde::Deserialize;

use crate::{
    AddressPolicy, OAuthError,
    hops::{Named, parse_https},
    http::{detail, plain_client, whole},
    redirect::same_issuer,
};

/// The PKCE method a server must advertise (RFC 7636 §4.2). `plain` protects nothing here.
const REQUIRED_PKCE_METHOD: &str = "S256";

/// The RFC 9728 well-known path prefix, used when a `401` challenge carries no
/// `resource_metadata` pointer of its own.
const PROTECTED_RESOURCE_WELL_KNOWN: &str = "/.well-known/oauth-protected-resource";

/// The RFC 8414 well-known path prefix for authorization-server metadata.
const AS_WELL_KNOWN: &str = "/.well-known/oauth-authorization-server";

/// The OpenID Connect Discovery path, the documented fallback when a server publishes its
/// metadata there instead (many do both).
const OIDC_WELL_KNOWN: &str = "/.well-known/openid-configuration";

/// A failure anywhere in the discovery chain. Every variant means the same to a person (this server
/// offers no sign-in that can be discovered); they are told apart so a diagnostic log says which
/// step gave up.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DiscoveryError {
    /// A discovery URL was not HTTPS, or was unparseable. Discovery decides where credentials
    /// are sent, so a plaintext hop is refused outright rather than warned about.
    #[error("oauth discovery: insecure or malformed URL: {0}")]
    InsecureUrl(String),
    /// A document from elsewhere names this machine, or a URL has an address the host's
    /// [`AddressPolicy`] refuses.
    #[error("oauth discovery: {0} is not an address to follow")]
    AddressRefused(String),
    /// The metadata a resource leads to describes a resource on another origin (RFC 9728 §3.3), so
    /// it says nothing about the one that was asked.
    #[error("oauth discovery: asked about {asked}, the document describes {claimed}")]
    ResourceMismatch {
        /// The resource that was asked.
        asked: String,
        /// The resource the document describes.
        claimed: String,
    },
    /// The resource answered, but not with a `401` bearer challenge naming its metadata, and
    /// no metadata document was found at the well-known location either.
    #[error("oauth discovery: {0} advertises no authorisation server")]
    NoAuthorizationServer(String),
    /// A metadata document was fetched but could not be parsed, or omitted a required field.
    #[error("oauth discovery: malformed metadata from {url}: {detail}")]
    MalformedMetadata {
        /// The document's URL.
        url: String,
        /// What was wrong with it.
        detail: String,
    },
    /// The metadata's `issuer` is not the issuer that was asked (RFC 8414 §3.3): the check that
    /// stops a compromised resource pointing a client at an attacker's endpoints.
    #[error("oauth discovery: issuer mismatch, asked {asked}, document claims {claimed}")]
    IssuerMismatch {
        /// The issuer metadata was requested for.
        asked: String,
        /// The issuer the document claimed to be.
        claimed: String,
    },
    /// The server does not advertise `S256` PKCE, so a public client's code exchange would be
    /// unprotected.
    #[error("oauth discovery: {0} does not support S256 PKCE")]
    NoPkce(String),
    /// The network request failed (unreachable, TLS failure, timeout).
    #[error("oauth discovery transport: {0}")]
    Transport(String),
    /// The server refused to register a client, or its answer named none.
    #[error("oauth registration at {url}: {detail}")]
    Registration {
        /// The registration endpoint.
        url: String,
        /// What it answered.
        detail: String,
    },
}

/// One authorisation server's advertised capabilities (RFC 8414), reduced to the fields this
/// client acts on.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct AuthServerMetadata {
    /// The server's canonical issuer identifier, validated against the one asked for.
    pub issuer: String,
    /// Where to send the user's browser to authorise.
    pub authorization_endpoint: String,
    /// Where to exchange the code, and later refresh.
    pub token_endpoint: String,
    /// Where to dynamically register a client (RFC 7591), when the server offers it. `None`
    /// means the client id must come from somewhere else.
    pub registration_endpoint: Option<String>,
    /// Where to revoke a token (RFC 7009), when advertised.
    pub revocation_endpoint: Option<String>,
    /// Where to ask who the token was issued to (OpenID Connect's `userinfo`), when advertised.
    /// `None` for a server that issues no identity: a plain OAuth server protecting mail has no
    /// reason to publish one, and a caller then knows nothing about the person and says nothing.
    pub userinfo_endpoint: Option<String>,
    /// The scopes the server says it supports, used to pick what to request.
    pub scopes_supported: Vec<String>,
    /// Where to end the session the browser holds (OpenID Connect RP-Initiated Logout), when
    /// advertised. Signing out locally does not need it; sending the person there as well is what
    /// stops the next sign-in from completing silently against a session they thought they left.
    pub end_session_endpoint: Option<String>,
    /// The `prompt` values the server accepts (OpenID Connect Prompt Create 1.0 adds `create` to
    /// the four RFC-defined ones). Empty for a server that advertises none, and a caller then
    /// sends no `prompt`: an unadvertised value is a guess, and a server is free to reject the
    /// request outright rather than ignore it.
    pub prompt_values_supported: Vec<String>,
    /// Whether the server returns an `iss` parameter on the authorisation response (RFC 9207).
    ///
    /// When it does, a client **must** check that value against
    /// [`issuer`](Self::issuer) before sending the code anywhere
    /// ([`ClientConfig::with_expected_issuer`](crate::ClientConfig::with_expected_issuer)): it is
    /// what defeats the mix-up attack, where a user with two accounts is sent to a malicious
    /// authorisation server that relays the request to an honest one and gets the honest server's
    /// code delivered to it. `draft-ietf-mailmaint-oauth-public` requires the parameter of a
    /// conforming server.
    ///
    /// `false` for a server that does not advertise it, and the check is then not merely
    /// skipped but *impossible*: there is nothing to compare. That is the pre-RFC-9207 status
    /// quo and not a reason to refuse a grant.
    pub issuer_parameter_supported: bool,
    /// The resource servers this issuer's tokens are for (`draft-ietf-mailmaint-oauth-public`
    /// §3.2): HTTPS URLs, or a bare host name for IMAP, SMTP and POP. Empty for an issuer that
    /// lists none, and a token may then reach a host only on the issuer's own registrable domain
    /// ([`token_may_reach`](crate::token_may_reach)).
    pub protected_resources: Vec<String>,
}

/// The raw RFC 8414 document, before validation.
#[derive(Deserialize)]
struct RawAuthServerMetadata {
    issuer: String,
    authorization_endpoint: Option<String>,
    token_endpoint: Option<String>,
    registration_endpoint: Option<String>,
    revocation_endpoint: Option<String>,
    userinfo_endpoint: Option<String>,
    #[serde(default)]
    scopes_supported: Vec<String>,
    #[serde(default)]
    code_challenge_methods_supported: Vec<String>,
    end_session_endpoint: Option<String>,
    #[serde(default)]
    prompt_values_supported: Vec<String>,
    #[serde(default)]
    authorization_response_iss_parameter_supported: bool,
    #[serde(default)]
    protected_resources: Vec<String>,
}

/// The raw RFC 9728 protected-resource document.
#[derive(Deserialize)]
struct RawResourceMetadata {
    #[serde(default)]
    resource: Option<String>,
    #[serde(default)]
    authorization_servers: Vec<String>,
}

/// What a protected resource says about itself (RFC 9728): which authorisation server issues
/// tokens for it, and the **canonical URI naming the resource itself**.
///
/// RFC 8707 lets an authorisation server issue tokens
/// scoped to a particular resource, and a server that does so rejects a request that fails to
/// say which one (`invalid_target`). So the URI discovered here has to ride on
/// the authorisation request, the code exchange **and** every refresh.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ProtectedResource {
    /// The canonical resource URI (the RFC 8707 `resource` parameter value), when the document
    /// names one. `None` for a server that publishes no `resource` field, and no target is then
    /// sent.
    pub resource: Option<String>,
    /// The issuer whose metadata describes how to get a token for this resource: the first of
    /// [`authorization_servers`](Self::authorization_servers).
    pub issuer: String,
    /// Every authorisation server the document names and that may be followed, by the rule the
    /// `issuer` is held to.
    pub authorization_servers: Vec<String>,
}

/// Builds a well-known metadata URL for `issuer` per RFC 8414 §3.1: the path prefix is
/// inserted **between** the issuer's host and its path, rather than appended, so
/// `https://host/tenant` becomes `https://host/.well-known/…/tenant`, not
/// `https://host/tenant/.well-known/…`. A path-less issuer just gets the prefix.
fn well_known_url(issuer: &url::Url, prefix: &str) -> String {
    let path = issuer.path().trim_end_matches('/');
    let mut url = issuer.clone();
    url.set_path(&format!("{prefix}{path}"));
    url.set_query(None);
    url.set_fragment(None);
    url.into()
}

/// The `resource_metadata` URL a `WWW-Authenticate` header points at, if any.
///
/// The header is a comma-separated list of challenges, each a scheme token optionally
/// followed by `name=value` auth-params (RFC 9110 §11.6.1). Only the one parameter is
/// needed, so rather than parsing the grammar this finds `resource_metadata=` and reads the
/// quoted (or bare) value that follows; commas and other schemes in the header are
/// irrelevant to that.
fn resource_metadata_url(header: &str) -> Option<String> {
    let start = header.find("resource_metadata")?;
    let rest = header[start + "resource_metadata".len()..].trim_start();
    let rest = rest.strip_prefix('=')?.trim_start();
    if let Some(quoted) = rest.strip_prefix('"') {
        quoted.find('"').map(|end| quoted[..end].to_owned())
    } else {
        let end = rest.find([',', ' ']).unwrap_or(rest.len());
        Some(rest[..end].to_owned()).filter(|value| !value.is_empty())
    }
}

/// The discovery chain, over the host's trust policy and `User-Agent`.
///
/// It follows **no redirects** (`draft-ietf-mailmaint-oauth-public` requires that of a metadata
/// fetch): a redirect moves a document to a URL the issuer did not name, and the issuer check would
/// then validate something that came from elsewhere. Only the opening request follows its own, and
/// only within the resource's origin.
#[derive(Debug, Clone)]
pub struct Discovery {
    http: reqwest::Client,
    addresses: AddressPolicy,
}

impl Discovery {
    /// Discovery that trusts what `tls` trusts, names itself `user_agent` and connects to
    /// `addresses`.
    ///
    /// # Errors
    ///
    /// [`OAuthError::Configuration`] if no HTTP client can be built from them.
    pub fn new(
        tls: &TlsClientConfig,
        user_agent: &UserAgent,
        addresses: AddressPolicy,
    ) -> Result<Self, OAuthError> {
        let http = plain_client(tls, user_agent, addresses)?;
        Ok(Self { http, addresses })
    }

    /// The client for a request to `url`, if its address is one to connect to.
    pub(crate) fn http_for(&self, url: &url::Url) -> Result<&reqwest::Client, DiscoveryError> {
        if self.addresses.admits(url) {
            Ok(&self.http)
        } else {
            Err(DiscoveryError::AddressRefused(url.to_string()))
        }
    }

    /// Finds the authorisation server protecting `resource_url`, and the resource's own canonical
    /// URI (RFC 9728).
    ///
    /// Sends an unauthenticated request, following a redirect within the resource's origin, and
    /// reads the `401`'s `WWW-Authenticate` challenge for a `resource_metadata` pointer; if the
    /// challenge carries none, asks the well-known location for the resource that answered. The
    /// issuer returned is the **first** advertised, since servers list them in order of preference.
    ///
    /// # Errors
    ///
    /// [`DiscoveryError::NoAuthorizationServer`] if neither route yields an issuer,
    /// [`DiscoveryError::InsecureUrl`] for a hop that is not HTTPS,
    /// [`DiscoveryError::AddressRefused`] for one that may not be followed,
    /// [`DiscoveryError::ResourceMismatch`] for a document about another origin, or a transport or
    /// parse error.
    pub async fn protected_resource(
        &self,
        resource_url: &str,
    ) -> Result<ProtectedResource, DiscoveryError> {
        let resource = parse_https(resource_url)?;
        let named = Named::by(&resource);
        let response = crate::resource_probe::send(self.http_for(&resource)?, &resource)
            .await
            .map_err(transport)?;
        let pointer = response
            .headers()
            .get(reqwest::header::WWW_AUTHENTICATE)
            .and_then(|value| value.to_str().ok())
            .and_then(resource_metadata_url);
        let metadata_url = match pointer {
            Some(url) => named.follow(&url)?,
            None => well_known_url(response.url(), PROTECTED_RESOURCE_WELL_KNOWN),
        };

        let metadata: RawResourceMetadata = self.fetch_json(&metadata_url).await?;
        let mut authorization_servers = metadata.authorization_servers;
        let issuer = authorization_servers
            .first()
            .ok_or_else(|| DiscoveryError::NoAuthorizationServer(resource_url.to_owned()))
            .and_then(|issuer| named.follow(issuer))?;
        authorization_servers.retain(|server| named.follow(server).is_ok());
        // The resource URI goes to the token endpoint and names where the token will be sent, so
        // it is held to the same rule as every other hop.
        let claimed = named.follow_any(metadata.resource.as_deref())?;
        // RFC 9728 §3.3 wants the very URL that was asked. Servers answer for a session URL, or for
        // their root, when a path under it is asked, so what is held to is the origin: nobody
        // describes a resource that is not theirs.
        if let Some(claimed) = &claimed
            && parse_https(claimed)?.origin() != resource.origin()
        {
            return Err(DiscoveryError::ResourceMismatch {
                asked: resource_url.to_owned(),
                claimed: claimed.clone(),
            });
        }
        Ok(ProtectedResource {
            resource: claimed,
            issuer,
            authorization_servers,
        })
    }

    /// Fetches and validates the metadata of the authorisation server `issuer` (RFC 8414).
    ///
    /// Asks the OAuth well-known location, then, when that answered without a usable document, the
    /// OpenID Connect one. The document is validated before it is trusted: its `issuer` must be the
    /// one asked for, it must name an authorisation **and** a token endpoint, and it must advertise
    /// `S256` PKCE.
    ///
    /// # Errors
    ///
    /// [`DiscoveryError::IssuerMismatch`], [`DiscoveryError::MalformedMetadata`],
    /// [`DiscoveryError::NoPkce`], [`DiscoveryError::InsecureUrl`],
    /// [`DiscoveryError::AddressRefused`], or a transport error.
    pub async fn auth_server(&self, issuer: &str) -> Result<AuthServerMetadata, DiscoveryError> {
        let parsed = parse_https(issuer)?;
        let oauth_url = well_known_url(&parsed, AS_WELL_KNOWN);
        // Many servers publish only the OIDC document, which the RFC names as the fallback. It is
        // on the same host, so a host that could not be reached is not asked again.
        let raw = match self.fetch_json::<RawAuthServerMetadata>(&oauth_url).await {
            Ok(raw) => raw,
            Err(unreached @ DiscoveryError::Transport(_)) => return Err(unreached),
            Err(_) => {
                self.fetch_json::<RawAuthServerMetadata>(&well_known_url(&parsed, OIDC_WELL_KNOWN))
                    .await?
            }
        };
        validate(raw, issuer, &oauth_url)
    }

    /// GETs `url` and decodes its JSON body, requiring a success status.
    async fn fetch_json<T: serde::de::DeserializeOwned>(
        &self,
        url: &str,
    ) -> Result<T, DiscoveryError> {
        let response = self
            .http_for(&parse_https(url)?)?
            .get(url)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(transport)?;
        let status = response.status();
        let body = whole(response).await.map_err(transport)?;
        let malformed = |detail: String| DiscoveryError::MalformedMetadata {
            url: url.to_owned(),
            detail,
        };
        if !status.is_success() {
            return Err(malformed(format!("http {}", status.as_u16())));
        }
        let body = body.ok_or_else(|| malformed("too large".to_owned()))?;
        serde_json::from_slice(&body).map_err(|err| malformed(err.to_string()))
    }
}

pub(crate) fn transport(error: reqwest::Error) -> DiscoveryError {
    DiscoveryError::Transport(detail(error))
}

/// Validates a fetched metadata document against the issuer it was asked of.
fn validate(
    raw: RawAuthServerMetadata,
    issuer: &str,
    url: &str,
) -> Result<AuthServerMetadata, DiscoveryError> {
    // RFC 8414 §3.3: the document must claim the issuer that was asked for.
    if !same_issuer(&raw.issuer, issuer) {
        return Err(DiscoveryError::IssuerMismatch {
            asked: issuer.to_owned(),
            claimed: raw.issuer,
        });
    }
    let missing = |field: &str| DiscoveryError::MalformedMetadata {
        url: url.to_owned(),
        detail: format!("no {field}"),
    };
    let authorization_endpoint = raw
        .authorization_endpoint
        .ok_or_else(|| missing("authorization_endpoint"))?;
    let token_endpoint = raw
        .token_endpoint
        .ok_or_else(|| missing("token_endpoint"))?;
    if !raw
        .code_challenge_methods_supported
        .iter()
        .any(|method| method == REQUIRED_PKCE_METHOD)
    {
        return Err(DiscoveryError::NoPkce(issuer.to_owned()));
    }
    let named = Named::by(&parse_https(issuer)?);
    Ok(AuthServerMetadata {
        issuer: raw.issuer,
        authorization_endpoint: named.follow(&authorization_endpoint)?,
        token_endpoint: named.follow(&token_endpoint)?,
        registration_endpoint: named.follow_any(raw.registration_endpoint.as_deref())?,
        revocation_endpoint: named.follow_any(raw.revocation_endpoint.as_deref())?,
        userinfo_endpoint: named.follow_any(raw.userinfo_endpoint.as_deref())?,
        scopes_supported: raw.scopes_supported,
        end_session_endpoint: named.follow_any(raw.end_session_endpoint.as_deref())?,
        prompt_values_supported: raw.prompt_values_supported,
        issuer_parameter_supported: raw.authorization_response_iss_parameter_supported,
        // Not followed, and not always a URL: a non-HTTP endpoint is listed by its bare host name.
        protected_resources: raw.protected_resources,
    })
}

#[cfg(test)]
#[path = "discovery_tests.rs"]
mod tests;
