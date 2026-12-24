//! [`JmapEndpoint`]: one per JMAP server per process, serving many users
//! (`docs/design/credential-source.md`, "Direct host").
//!
//! The endpoint holds what is expensive and safe to share: the HTTP client and its connections,
//! the TLS configuration, the retry policy. What belongs to a user is kept per
//! [`CredentialSubject`], never per origin, because two users of one server have different
//! sessions: the session document, the scheme their server asked for, the connection facts, and
//! the request gate (`engine_http::HttpEndpoint`). [`bind`](JmapEndpoint::bind) gives the cheap
//! per-user handle; [`JmapBinding::connect`] makes no request when the subject's session is
//! cached.
//!
//! A cached session is dropped for that subject alone when an answer carries another
//! `sessionState` (RFC 8620 §2) or the server refuses the credential; the next connect fetches
//! it again. Entries are also evicted by [`EndpointLimits`]. A host with calls of its own to the
//! same accounts shares what it holds: the session it read ([`JmapBinding::with_session`]) and
//! one gate for its requests and the engine's ([`JmapBinding::with_gate`]).
//!
//! [`JmapClient::connect`](crate::JmapClient::connect) is this path too: a private endpoint,
//! one bind, one connect.

use std::sync::{Arc, Mutex};

use engine_core::ids::SharedAccountId;
use engine_http::{HttpEndpoint, ObservedConnection, RequestGate};
use engine_provider::{
    ConnectObserver, ConnectStep, CredentialSource, CredentialSubject, EndpointLimits,
    IgnoreConnectSteps, SubjectCache,
};
use engine_tls::TlsClientConfig;
use reqwest::Url;

use crate::{
    JmapClient, JmapError, Session, SessionUrlPolicy, auth::NegotiatedScheme,
    session_document::SessionDocument, session_fetch::fetch_session, session_urls::resolve_against,
    transport::Transport,
};

/// How to reach one JMAP server, whoever signs in to it.
#[derive(Clone)]
pub struct JmapEndpointConfig {
    pub(crate) base_url: String,
    pub(crate) session_path: String,
    pub(crate) session_urls: SessionUrlPolicy,
    pub(crate) tls: TlsClientConfig,
    pub(crate) retry: engine_http::RetryConfig,
    pub(crate) user_agent: engine_http::UserAgent,
    pub(crate) connect_observer: Option<Arc<dyn ConnectObserver>>,
    pub(crate) limits: EndpointLimits,
}

impl core::fmt::Debug for JmapEndpointConfig {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("JmapEndpointConfig")
            .field("base_url", &self.base_url)
            .field("session_path", &self.session_path)
            .field("session_urls", &self.session_urls)
            .field("user_agent", &self.user_agent)
            .finish_non_exhaustive()
    }
}

impl JmapEndpointConfig {
    /// The server at `base_url` (such as `https://jmap.example.com`), naming `user_agent` in
    /// every request, discovering its session at `/.well-known/jmap` and rebasing advertised
    /// URLs onto the connection.
    #[must_use]
    pub fn new(base_url: impl Into<String>, user_agent: engine_http::UserAgent) -> Self {
        Self {
            base_url: base_url.into(),
            session_path: "/.well-known/jmap".to_owned(),
            session_urls: SessionUrlPolicy::RebaseToConnection,
            tls: TlsClientConfig::default(),
            retry: engine_http::RetryConfig::default(),
            user_agent,
            connect_observer: None,
            limits: EndpointLimits::new(),
        }
    }

    /// Overrides the session-discovery path (default `/.well-known/jmap`).
    #[must_use]
    pub fn with_session_path(mut self, path: impl Into<String>) -> Self {
        self.session_path = path.into();
        self
    }

    /// Overrides how advertised session URLs are resolved.
    #[must_use]
    pub fn with_session_urls(mut self, policy: SessionUrlPolicy) -> Self {
        self.session_urls = policy;
        self
    }

    /// Sets the TLS trust policy (defaults to the hermetic bundled roots,
    /// `docs/agent-guidance/tls.md`).
    #[must_use]
    pub fn with_tls(mut self, tls: TlsClientConfig) -> Self {
        self.tls = tls;
        self
    }

    /// Sets the throttling policy (defaults to waiting a `429` out,
    /// `docs/agent-guidance/http-throttling.md`). On an endpoint its gate is a template: each
    /// subject gets a gate of its own.
    #[must_use]
    pub fn with_retry(mut self, retry: engine_http::RetryConfig) -> Self {
        self.retry = retry;
        self
    }

    /// Observes the connect phase of every client this endpoint connects: one
    /// [`ConnectStep::Redirected`] per well-known hop and
    /// [`ConnectStep::Authenticated`] when the server serves the session (neither when the
    /// subject's session was cached or handed over), then [`ConnectStep::Discovered`] naming the
    /// `apiUrl`. No TLS step: an HTTP adapter learns its TLS version from a response
    /// (`docs/agent-guidance/tls.md`).
    #[must_use]
    pub fn with_connect_observer(mut self, observer: Arc<dyn ConnectObserver>) -> Self {
        self.connect_observer = Some(observer);
        self
    }

    /// Bounds what the endpoint remembers per subject. The defaults apply otherwise
    /// ([`EndpointLimits::new`]).
    #[must_use]
    pub fn with_limits(mut self, limits: EndpointLimits) -> Self {
        self.limits = limits;
        self
    }
}

/// What the endpoint keeps for one subject. A client holds its own copy of the `Arc`, so
/// dropping the cache entry never disturbs a client already connected.
#[derive(Default)]
pub(crate) struct SubjectState {
    pub(crate) scheme: NegotiatedScheme,
    pub(crate) connection: ObservedConnection,
    session: Mutex<Option<Arc<SessionDocument>>>,
}

impl SubjectState {
    fn cached(&self) -> Option<Arc<SessionDocument>> {
        self.session.lock().expect("session lock").clone()
    }

    fn keep(&self, served: Arc<SessionDocument>) {
        *self.session.lock().expect("session lock") = Some(served);
    }
}

struct Shared {
    base: Url,
    session_path: String,
    session_urls: SessionUrlPolicy,
    http: HttpEndpoint,
    observer: Option<Arc<dyn ConnectObserver>>,
    subjects: SubjectCache<SubjectState>,
}

impl Shared {
    /// Where discovery starts. The session path is configuration, not something a server said, so
    /// an override pointing at a public hostname gets the same rebase every configured URL gets.
    fn start(&self) -> Result<String, JmapError> {
        resolve_against(&self.base, &self.session_path, self.session_urls)
    }

    fn observer(&self) -> &dyn ConnectObserver {
        self.observer.as_deref().unwrap_or(&IgnoreConnectSteps)
    }
}

/// One JMAP server, shared by every user of it in this process. Cheap to clone.
#[derive(Clone)]
pub struct JmapEndpoint(Arc<Shared>);

impl core::fmt::Debug for JmapEndpoint {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("JmapEndpoint")
            .field("subjects", &self.0.subjects)
            .finish_non_exhaustive()
    }
}

impl JmapEndpoint {
    /// The endpoint for the server `config` names.
    ///
    /// # Errors
    ///
    /// [`JmapError`] on a bad base URL, or an HTTP client that cannot be built.
    pub fn new(config: JmapEndpointConfig) -> Result<Self, JmapError> {
        let base = Url::parse(&config.base_url)
            .map_err(|e| JmapError::session(format!("bad base_url {:?}: {e}", config.base_url)))?;
        let retry = config
            .retry
            .labelled("jmap")
            // A concurrency refusal arrives as a `400`, which the shared status rule
            // reads as a request defect rather than as "not yet". See `JmapThrottles`.
            .classifying(Arc::new(crate::error::JmapThrottles));
        let http = HttpEndpoint::new(
            &config.tls,
            &config.user_agent,
            base.clone(),
            retry,
            config.limits,
        )?;
        Ok(Self(Arc::new(Shared {
            base,
            session_path: config.session_path,
            session_urls: config.session_urls,
            http,
            observer: config.connect_observer,
            subjects: SubjectCache::new(config.limits),
        })))
    }

    /// The handle for `source`'s subject. No I/O.
    #[must_use]
    pub fn bind(&self, source: Arc<dyn CredentialSource>) -> JmapBinding {
        JmapBinding {
            endpoint: self.clone(),
            source,
            shared_account: None,
            session: None,
            gate: None,
        }
    }

    /// Forgets everything kept for `subject` (sign-out).
    pub fn forget(&self, subject: &CredentialSubject) {
        self.0.subjects.invalidate(subject);
        self.0.http.forget(subject);
    }
}

/// One user's handle on a [`JmapEndpoint`].
pub struct JmapBinding {
    endpoint: JmapEndpoint,
    source: Arc<dyn CredentialSource>,
    shared_account: Option<SharedAccountId>,
    session: Option<Arc<SessionDocument>>,
    gate: Option<RequestGate>,
}

impl core::fmt::Debug for JmapBinding {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("JmapBinding")
            .field("shared_account", &self.shared_account)
            .finish_non_exhaustive()
    }
}

impl JmapBinding {
    /// Binds the client to a mailbox shared **with** the credential
    /// ([`JmapConfig::with_shared_account`](crate::JmapConfig::with_shared_account)).
    #[must_use]
    pub fn with_shared_account(mut self, handle: SharedAccountId) -> Self {
        self.shared_account = Some(handle);
        self
    }

    /// Sends this user's requests through `gate` instead of the subject's own: for a host with
    /// calls of its own to the same account, held with the engine's to the one
    /// `maxConcurrentRequests` the server applies to both (RFC 8620 §2).
    ///
    /// Give every binding of the account the same gate; a connect lowers it to what the session
    /// allows. The host waits for a permit around each call it sends, and holds none while it
    /// awaits the engine: at a ceiling of one the engine would wait for that permit for ever.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use std::sync::Arc;
    ///
    /// use engine_http::RequestGate;
    /// use engine_provider::CredentialSource;
    /// use provider_jmap::{JmapEndpoint, JmapError};
    ///
    /// # async fn call_of_the_hosts_own() {}
    /// # async fn host(
    /// #     endpoint: &JmapEndpoint,
    /// #     source: Arc<dyn CredentialSource>,
    /// # ) -> Result<(), JmapError> {
    /// let gate = RequestGate::new();
    /// let client = endpoint
    ///     .bind(source)
    ///     .with_gate(gate.clone())
    ///     .connect()
    ///     .await?;
    /// {
    ///     let _permit = gate.acquire().await;
    ///     call_of_the_hosts_own().await;
    /// }
    /// # Ok(()) }
    /// ```
    #[must_use]
    pub fn with_gate(mut self, gate: RequestGate) -> Self {
        self.gate = Some(gate);
        self
    }

    /// Connects over `session`, which the host read for this same user, where the endpoint has
    /// none cached. No request is made for it.
    ///
    /// It is held to what a session read here is: [`connect`](Self::connect) fails on one it
    /// cannot read, or whose server discovery could not have led to, and each request after it
    /// goes only where the credential may. Once taken it is the subject's cached session.
    ///
    /// The host keeps its document current: a cached session is dropped when an answer names
    /// another `sessionState`, and the next connect takes the host's again, as old as it is. The
    /// client reports no HTTP or TLS version before its first request.
    #[must_use]
    pub fn with_session(mut self, session: Arc<SessionDocument>) -> Self {
        self.session = Some(session);
        self
    }

    /// Connects: the subject's cached session when there is one, or the one the host handed over
    /// ([`with_session`](Self::with_session)), with no request; otherwise discovers it as
    /// [`JmapClient::connect`](crate::JmapClient::connect) describes.
    ///
    /// Where a session it did not read just now does not list the shared account this binding
    /// names, it reads the session before that is an answer: the account may have been shared
    /// since.
    ///
    /// # Errors
    ///
    /// [`JmapError::NoSuchAccount`] when a session read for this connect does not list the shared
    /// account; [`JmapError`] on a transport/HTTP failure, a refused or unavailable credential, or
    /// a malformed or incomplete session.
    pub async fn connect(self) -> Result<JmapClient, JmapError> {
        let subjects = &self.endpoint.0.subjects;
        let subject = self.source.subject();
        let kept = subjects.get_or_insert_with(subject, SubjectState::default);
        let mut state = Arc::clone(&kept);
        let held = match (state.cached(), self.session.clone()) {
            (Some(cached), _) => Some(cached),
            (None, Some(handed)) => Some(handed.reached_from(&self.endpoint.0.start()?)?),
            (None, None) => None,
        };
        if let Some(held) = held {
            match self.client(&held, &state) {
                Ok(client) => {
                    state.keep(held);
                    return Ok(client);
                }
                // What is kept stays until the session has been read again: it serves the
                // credential's other accounts, also where that read fails.
                Err(JmapError::NoSuchAccount) => state = Arc::default(),
                Err(error) => return Err(error),
            }
        }
        let served = Arc::new(self.discover(&state).await?);
        let client = self.client(&served, &state);
        // One that lacks an account is still this subject's session; one that cannot be read is
        // not kept.
        if matches!(client, Ok(_) | Err(JmapError::NoSuchAccount)) {
            state.keep(served);
            // In place of what was kept, unless that was replaced or forgotten meanwhile.
            if !Arc::ptr_eq(&state, &kept) && subjects.invalidate_if_current(subject, &kept) {
                subjects.insert(subject, state);
            }
        }
        client
    }

    /// The subject's requests, under the scheme and the gate kept for it.
    fn transport(&self, state: &Arc<SubjectState>) -> Transport {
        let (http, source) = (&self.endpoint.0.http, Arc::clone(&self.source));
        let http = match &self.gate {
            Some(gate) => http.bind_gated(source, gate.clone()),
            None => http.bind(source),
        };
        Transport::from_parts(http, Arc::clone(state))
    }

    async fn discover(&self, state: &Arc<SubjectState>) -> Result<SessionDocument, JmapError> {
        let shared = &self.endpoint.0;
        fetch_session(&self.transport(state), shared.start()?, shared.observer()).await
    }

    /// The client over `served`. No I/O.
    fn client(
        &self,
        served: &SessionDocument,
        state: &Arc<SubjectState>,
    ) -> Result<JmapClient, JmapError> {
        let shared = &self.endpoint.0;
        // The session resolves against the URL that served it, not the URL discovery
        // started from. A chain that changed origin means the advertised `apiUrl`
        // belongs to the new one, and rebasing it onto the old one aims every method
        // call at a host that never had the session.
        let session = Session::parse(
            &served.document,
            &served.served_by,
            shared.session_urls,
            self.shared_account.as_ref(),
        )?;
        let transport = self.transport(state);
        // What this server said it allows, stated once for the whole account. RFC 8620 §2
        // scopes `maxConcurrentRequests` to the API endpoint and defines no companion for
        // downloads, but a server may apply one number to both and Stalwart does, so it
        // bounds a body warm too (`docs/agent-guidance/http-throttling.md`).
        transport
            .gate()
            .narrow_to(session.limits().max_concurrent_requests);
        // The endpoint every method call will go to: the last thing connect resolves, and
        // (under `RebaseToConnection`) the one derived from the connection origin.
        shared
            .observer()
            .step(&ConnectStep::discovered(session.api_url()));
        let staleness = Staleness {
            endpoint: self.endpoint.clone(),
            subject: self.source.subject().clone(),
            state: Arc::clone(state),
        };
        Ok(JmapClient::assemble(transport, session, staleness))
    }
}

/// How a connected client tells its endpoint that the session it was built from is stale.
pub(crate) struct Staleness {
    endpoint: JmapEndpoint,
    subject: CredentialSubject,
    state: Arc<SubjectState>,
}

impl Staleness {
    /// Drops this subject's entry, unless a newer one has replaced the one this client was
    /// built from. Other subjects are never touched.
    pub(crate) fn mark(&self) {
        self.endpoint
            .0
            .subjects
            .invalidate_if_current(&self.subject, &self.state);
    }
}

#[cfg(test)]
#[path = "endpoint_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "endpoint_session_tests.rs"]
mod session_tests;

impl JmapError {
    /// Whether the server refused the credential (a `401` that survived the replacement), so a
    /// session cached under it can no longer be trusted.
    pub(crate) fn is_credential_refusal(&self) -> bool {
        match self {
            Self::Status { status, .. } => *status == 401,
            Self::Credential(source) => source.is_credential_failure(),
            _ => false,
        }
    }
}
