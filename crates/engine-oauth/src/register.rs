//! RFC 7591 **dynamic client registration**: a client id for a server the host has never met.
//!
//! An installed client cannot ship a pre-registered `client_id` for every self-hosted server. RFC
//! 7591 is the standard answer: POST a client description to the `registration_endpoint` that the
//! authorisation server's metadata advertises, and get a `client_id` back.
//!
//! Nothing obliges a server to offer open registration, and one that does may withdraw it, so a
//! failed registration means what a failed discovery means: ask for a password or an app token. A
//! host stores the `client_id` with the grant, so that this runs once per sign-in and a refresh
//! names the client the grant was issued to.

use engine_provider::Secret;
use serde::{Deserialize, Serialize};

use crate::{
    AuthServerMetadata, Discovery, DiscoveryError, discovery::transport, hops::parse_https,
    http::whole,
};

/// How a host describes itself to a server it registers with.
///
/// `software_id` is the closest thing to a client id of one's own that the standard allows: a value
/// (RFC 7591 §2 suggests a UUID) assigned once and **identical across every install and version**,
/// so a server can recognise which software is registering. The version moves with each release.
///
/// The branded links a consent screen can show (`client_uri`, `logo_uri`, `tos_uri`, `policy_uri`)
/// are not sent.
#[derive(Debug, Clone)]
pub struct Software {
    name: String,
    id: String,
    version: String,
}

impl Software {
    /// The software called `name` on a consent screen, with its stable `id` and this `version`.
    pub fn new(name: impl Into<String>, id: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            id: id.into(),
            version: version.into(),
        }
    }
}

/// What a completed registration gave.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct RegisteredClient {
    /// The client id the server issued. Not a secret.
    pub client_id: String,
    /// A client secret, when the server issued one although a public client was asked for. A
    /// server that issues one generally requires it with every token request.
    pub client_secret: Option<Secret>,
}

/// The registration request body (RFC 7591 §2).
#[derive(Serialize)]
struct RegistrationRequest<'a> {
    client_name: &'a str,
    software_id: &'a str,
    software_version: &'a str,
    redirect_uris: [&'a str; 1],
    grant_types: [&'a str; 2],
    response_types: [&'a str; 1],
    /// `none` declares a public client: PKCE protects the exchange, and there is no secret.
    token_endpoint_auth_method: &'a str,
    /// `native` says this is an installed app, which is what makes a `redirect_uri` that is not
    /// HTTPS acceptable (RFC 8252).
    application_type: &'a str,
    scope: &'a str,
}

/// The success body, reduced to what is kept.
#[derive(Deserialize)]
struct RegistrationResponse {
    client_id: String,
    client_secret: Option<String>,
}

impl Discovery {
    /// Registers `software` as a new public client of the server `metadata` describes, returning to
    /// `redirect_uri` and asking for `scopes`.
    ///
    /// # Errors
    ///
    /// [`DiscoveryError::Registration`] if the server offers no registration, refuses this one or
    /// answers with no client id, [`DiscoveryError::AddressRefused`] if its address may not be
    /// connected to, or [`DiscoveryError::Transport`] on a network failure.
    pub async fn register(
        &self,
        metadata: &AuthServerMetadata,
        software: &Software,
        redirect_uri: &str,
        scopes: &[String],
    ) -> Result<RegisteredClient, DiscoveryError> {
        let refused = |url: &str, detail: String| DiscoveryError::Registration {
            url: url.to_owned(),
            detail,
        };
        let endpoint = metadata
            .registration_endpoint
            .as_deref()
            .ok_or_else(|| refused(&metadata.issuer, "none is offered".to_owned()))?;
        let request = RegistrationRequest {
            client_name: &software.name,
            software_id: &software.id,
            software_version: &software.version,
            redirect_uris: [redirect_uri],
            grant_types: ["authorization_code", "refresh_token"],
            response_types: ["code"],
            token_endpoint_auth_method: "none",
            application_type: "native",
            scope: &scopes.join(" "),
        };
        let response = self
            .http_for(&parse_https(endpoint)?)?
            .post(endpoint)
            .json(&request)
            .send()
            .await
            .map_err(transport)?;
        let status = response.status();
        if !status.is_success() {
            return Err(refused(endpoint, format!("http {}", status.as_u16())));
        }
        let body = whole(response).await.map_err(transport)?;
        let body = body.ok_or_else(|| refused(endpoint, "too large".to_owned()))?;
        let issued: RegistrationResponse =
            serde_json::from_slice(&body).map_err(|error| refused(endpoint, error.to_string()))?;
        Ok(RegisteredClient {
            client_id: issued.client_id,
            client_secret: issued.client_secret.map(Secret::new),
        })
    }
}

#[cfg(test)]
#[path = "register_tests.rs"]
mod tests;
