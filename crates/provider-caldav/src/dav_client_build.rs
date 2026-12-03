//! Building a [`DavClient`] for an account, and what its credential may be sent to.

use std::sync::Arc;

use engine_http::{AuthenticatedClient, ObservedConnection, RetryConfig};
use engine_provider::{CredentialFailure, CredentialSource, FixedCredential};
use engine_tls::TlsClientConfig;

use super::DavClient;
#[allow(deprecated)]
use crate::credential_hosts::{self, CredentialHosts};
use crate::{
    credential_scope::{CredentialScope, ScopeSnapshot},
    dav_endpoint::{DavEndpoint, DavEndpointConfig, Staleness},
    error::CalDavError,
    transport::Credentials,
};

impl DavClient {
    /// A transport against `base_url` with a fixed credential under a subject of its own: the
    /// tests' and examples' shorthand for [`from_source`](Self::from_source).
    ///
    /// # Errors
    ///
    /// As [`from_source`](Self::from_source).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn new(
        base_url: &str,
        credentials: Credentials,
        tls: &TlsClientConfig,
        retry: &RetryConfig,
        user_agent: &engine_http::UserAgent,
    ) -> Result<Self, CalDavError> {
        let source = Arc::new(FixedCredential::unique(credentials.into()));
        Self::from_source(base_url, source, tls, retry, user_agent)
    }

    /// Builds a transport against `base_url` (the server origin), asking `source` for the
    /// credential on each request that carries it. Redirect-following is disabled so discovery
    /// handles the well-known `307` itself.
    ///
    /// # Errors
    ///
    /// Returns [`CalDavError`] if `base_url` is not a valid URL or the HTTP client
    /// cannot be built.
    ///
    /// `tls` carries the host's trust policy (`docs/agent-guidance/tls.md`); the
    /// library builds no trust store of its own.
    pub(crate) fn from_source(
        base_url: &str,
        source: Arc<dyn CredentialSource>,
        tls: &TlsClientConfig,
        retry: &RetryConfig,
        user_agent: &engine_http::UserAgent,
    ) -> Result<Self, CalDavError> {
        let gate = retry.gate().clone();
        let config = DavEndpointConfig::new(base_url, user_agent.clone())
            .with_tls(tls.clone())
            .with_retry(retry.clone());
        Ok(DavEndpoint::new(config)?
            .bind(source)
            .with_gate(gate)
            .client())
    }

    /// A transport on `http`, the bound client of the account configured at `base`. The
    /// configured server is trusted only once admitted, like every origin discovery reaches: a
    /// scope never holds an origin the credential may not go to.
    pub(crate) fn from_parts(
        http: AuthenticatedClient,
        base: reqwest::Url,
        connection: Arc<ObservedConnection>,
        stale: Option<Staleness>,
    ) -> Self {
        Self {
            scope: if http.admits(&base) {
                CredentialScope::new(&base)
            } else {
                CredentialScope::empty()
            },
            http,
            base: std::sync::RwLock::new(base),
            context: std::sync::RwLock::new(engine_core::dav_href::HrefContext::unbound()),
            credential_hosts: None,
            connection,
            stale,
        }
    }
}

impl DavClient {
    /// Drops this subject's kept discovery: the credential was refused, so what was learned
    /// under it is not to be trusted. Other subjects are never touched.
    pub(super) fn mark_stale(&self) {
        if let Some(stale) = &self.stale {
            stale.mark();
        }
    }

    /// Trusts and answers what an earlier connection of this subject did, as far as the
    /// credential may still go there.
    pub(crate) fn restore_scope(&self, snapshot: &ScopeSnapshot) {
        self.scope.restore(snapshot, |url| self.admits(url));
    }

    /// Lets `policy` refuse an origin discovery would move the credential to.
    #[must_use]
    #[allow(deprecated)]
    pub(crate) fn with_credential_hosts(
        mut self,
        policy: Option<Arc<dyn CredentialHosts>>,
    ) -> Self {
        self.credential_hosts = policy;
        if !self.admits(&self.base()) {
            self.scope = CredentialScope::empty();
        }
        self
    }

    /// Whether `url`'s origin may ever receive the credential: the engine's plaintext rule and
    /// the source's `permits` ([`AuthenticatedClient::admits`]), and the deprecated host policy
    /// where one is set. Discovery asks it of its start before anything is sent
    /// (`discovery::trusted_start`), so a configured server that may not receive the credential
    /// is never dialled, and of every origin it moves to.
    pub(super) fn admits(&self, url: &reqwest::Url) -> bool {
        self.admission(url).is_ok()
    }

    /// [`admits`](Self::admits), with the refusal's kind: the engine's plaintext rule
    /// (`Insecure` on a configured server in clear, `LedToInsecure` on an origin discovery was
    /// led to from one the rule accepts), the source's `permits` or the deprecated host policy
    /// (`NotPermitted`).
    pub(super) fn admission(&self, url: &reqwest::Url) -> Result<(), CredentialFailure> {
        self.http.admit(url)?;
        if credential_hosts::permitted(self.credential_hosts.as_ref(), url.as_str()) {
            Ok(())
        } else {
            Err(CredentialFailure::not_permitted(
                "the host's credential-host policy does not permit this origin",
            ))
        }
    }
}
