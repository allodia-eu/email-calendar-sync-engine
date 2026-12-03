//! [`HttpEndpoint`]: the shareable half of an authenticated HTTP client, built once per backend
//! per process (`docs/design/credential-source.md`, "Direct host").
//!
//! One `reqwest` client (its connections, its TLS configuration, no cookie store, no redirect),
//! the configured origin, the retry policy, and one [`RequestGate`] per [`CredentialSubject`].
//! [`bind`](HttpEndpoint::bind) gives the per-user [`AuthenticatedClient`]: no I/O, and a cheap
//! clone of the shared client. Sharing connections across users is safe because `Authorization`
//! travels on each request and nothing else is kept between them.
//!
//! The gate is per subject, not per endpoint: a server's `maxConcurrentRequests` and its
//! throttling are per account, so one user's `429` must never slow another's requests.
//! Every `AuthenticatedClient` is built here, `AuthenticatedClient::new` included (it is a
//! private endpoint and a bind), so there is one code path.

use std::sync::Arc;

use engine_provider::{CredentialSource, EndpointLimits, SubjectCache};
use reqwest::Url;

use crate::{AuthenticatedClient, RequestGate, RetryConfig, SendError, UserAgent};

/// The shared client of one backend: one per backend per process.
#[derive(Debug, Clone)]
pub struct HttpEndpoint {
    client: reqwest::Client,
    configured: Url,
    retry: RetryConfig,
    gates: Arc<SubjectCache<RequestGate>>,
}

impl HttpEndpoint {
    /// The endpoint for the backend configured at `configured`, trusting per `tls`, naming
    /// `user_agent`, waiting out throttles as `retry` says. `retry`'s own gate is only a
    /// template: each subject gets a gate of its own, remembered under `limits`.
    ///
    /// # Errors
    ///
    /// [`SendError`] when the HTTP client cannot be built (a TLS backend that cannot start).
    pub fn new(
        tls: &engine_tls::TlsClientConfig,
        user_agent: &UserAgent,
        configured: Url,
        retry: RetryConfig,
        limits: EndpointLimits,
    ) -> Result<Self, SendError> {
        let client = crate::deadline::client_for(tls, user_agent, &configured)
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self {
            client,
            configured,
            retry,
            gates: Arc::new(SubjectCache::new(limits)),
        })
    }

    /// The client for `source`'s subject. Two binds of one subject share a gate; two subjects
    /// never do. No I/O.
    #[must_use]
    pub fn bind(&self, source: Arc<dyn CredentialSource>) -> AuthenticatedClient {
        let gate = self
            .gates
            .get_or_insert_with(source.subject(), RequestGate::new);
        self.bound(source, RequestGate::clone(&gate), Some(gate))
    }

    /// [`bind`](Self::bind) on a gate the host chose, for an account whose gate the host
    /// already shares across its own providers.
    #[must_use]
    pub fn bind_gated(
        &self,
        source: Arc<dyn CredentialSource>,
        gate: RequestGate,
    ) -> AuthenticatedClient {
        self.bound(source, gate, None)
    }

    fn bound(
        &self,
        source: Arc<dyn CredentialSource>,
        gate: RequestGate,
        lease: Option<Arc<RequestGate>>,
    ) -> AuthenticatedClient {
        AuthenticatedClient::from_parts(
            self.client.clone(),
            self.configured.clone(),
            source,
            self.retry.clone().gated(gate),
            lease,
        )
    }

    /// Forgets `subject`'s gate (sign-out).
    pub fn forget(&self, subject: &engine_provider::CredentialSubject) {
        self.gates.invalidate(subject);
    }

    /// The origin the host configured the backend at.
    #[must_use]
    pub fn configured(&self) -> &Url {
        &self.configured
    }
}

#[cfg(test)]
#[path = "endpoint_tests.rs"]
mod tests;
