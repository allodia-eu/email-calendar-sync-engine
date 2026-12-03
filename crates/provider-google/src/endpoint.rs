//! [`GoogleEndpoint`]: one per Google root per process, serving many users
//! (`docs/design/credential-source.md`, "Direct host").
//!
//! Google has no session to keep, so the endpoint shares the HTTP client and its connections,
//! the TLS configuration, the client content URLs are fetched on, and the retry policy. What is
//! per user is the request gate (`engine_http::HttpEndpoint`), one per [`CredentialSubject`]:
//! Gmail's quota is per user, so one user's `429` never slows another's requests.
//! [`bind`](GoogleEndpoint::bind) gives the per-user [`GoogleClient`], with no I/O.
//! [`GoogleClient::with_base_and_source`] and its siblings are this path too: a private
//! endpoint, one bind.

use std::sync::Arc;

use engine_http::{HttpEndpoint, RequestGate, RetryConfig};
use engine_provider::{CredentialSource, CredentialSubject, EndpointLimits};
use engine_tls::TlsClientConfig;

use crate::{GoogleClient, error::GoogleError, http_transport::HttpTransport};

/// One Google API root, shared by every user of it in this process. Cheap to clone.
#[derive(Debug, Clone)]
pub struct GoogleEndpoint {
    base: String,
    http: HttpEndpoint,
    anonymous: reqwest::Client,
}

impl GoogleEndpoint {
    /// The endpoint for the Google API root, trusting per `tls` (`docs/agent-guidance/tls.md`),
    /// waiting out throttles as `retry` says (`docs/agent-guidance/http-throttling.md`; its gate
    /// is a template, each subject gets a gate of its own) and naming `user_agent`. `limits`
    /// bounds the gates remembered.
    ///
    /// # Errors
    ///
    /// [`GoogleError::Transport`] if the HTTP client cannot be built.
    pub fn google(
        tls: &TlsClientConfig,
        retry: &RetryConfig,
        user_agent: &engine_http::UserAgent,
        limits: EndpointLimits,
    ) -> Result<Self, GoogleError> {
        Self::new(
            crate::transport::GOOGLE_BASE,
            tls,
            retry,
            user_agent,
            limits,
        )
    }

    /// [`google`](Self::google) against another base origin: a forward proxy, a sovereign cloud's
    /// endpoint, a fixture server. The base is the configured origin: a token goes over plaintext
    /// only when it is on loopback.
    ///
    /// # Errors
    ///
    /// [`GoogleError::Protocol`] if `base` is not an absolute URL, [`GoogleError::Transport`] if
    /// the HTTP client cannot be built.
    pub fn new(
        base: &str,
        tls: &TlsClientConfig,
        retry: &RetryConfig,
        user_agent: &engine_http::UserAgent,
        limits: EndpointLimits,
    ) -> Result<Self, GoogleError> {
        // Not echoed: a host may have put a credential in it.
        let configured = reqwest::Url::parse(base)
            .map_err(|_| GoogleError::protocol("the Google base is not an absolute URL"))?;
        Ok(Self {
            base: base.to_owned(),
            http: HttpEndpoint::new(
                tls,
                user_agent,
                configured,
                retry
                    .clone()
                    .labelled("gmail")
                    // Gmail's per-minute quota refusal is a `403`, which the shared status rule
                    // reads as "not allowed" rather than "not yet". See `throttle.rs`.
                    .classifying(Arc::new(crate::throttle::GoogleThrottles)),
                limits,
            )?,
            anonymous: engine_http::client(tls, user_agent).build()?,
        })
    }

    /// The client for `source`'s subject, for its own mailbox; no I/O. Its token
    /// comes from `source` on every request, and its gate is the subject's.
    #[must_use]
    pub fn bind(&self, source: Arc<dyn CredentialSource>) -> GoogleClient {
        let subject = source.subject().clone();
        let transport = self.transport(source, None);
        GoogleClient::with_transport(Box::new(transport), self.base.clone()).signed_in_as(subject)
    }

    /// Forgets the gate kept for `subject` (sign-out).
    pub fn forget(&self, subject: &CredentialSubject) {
        self.http.forget(subject);
    }

    /// A transport for `source`, on `gate` when the host chose one.
    pub(crate) fn transport(
        &self,
        source: Arc<dyn CredentialSource>,
        gate: Option<RequestGate>,
    ) -> HttpTransport {
        let http = match gate {
            Some(gate) => self.http.bind_gated(source, gate),
            None => self.http.bind(source),
        };
        HttpTransport::from_parts(http, self.anonymous.clone())
    }
}

#[cfg(test)]
#[path = "endpoint_tests.rs"]
mod tests;
