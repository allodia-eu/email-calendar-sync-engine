//! [`DavEndpoint`]: one per CalDAV or CardDAV server per process, serving many users
//! (`docs/design/credential-source.md`, "Direct host").
//!
//! The endpoint shares the HTTP client and its connections, the TLS configuration and the retry
//! policy. What a connection learns is kept per [`CredentialSubject`], never per origin, because
//! two users of one server have different homes and a different say over which origins answered
//! their credential: the home discovery settled on, whether the server schedules, the classes
//! it advertised, the origins trusted and answered, the connection facts, and the request gate
//! (`engine_http::HttpEndpoint`). [`bind`](DavEndpoint::bind) gives the cheap per-user handle,
//! and connecting through it repeats no discovery when the subject's is kept.
//!
//! A refused credential (`401` after the replacement) drops that subject's discovery alone.
//! Entries are also evicted by [`EndpointLimits`]. [`CalDavProvider::connect`],
//! [`CardDavProvider::connect`] and [`TalkMeetings::from_credential_source`] are this path too:
//! a private endpoint, one bind.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use engine_core::ids::SharedAccountId;
use engine_http::{HttpEndpoint, ObservedConnection, RequestGate};
use engine_provider::{
    ConnectObserver, CredentialSource, CredentialSubject, EndpointLimits, ProviderResult,
    SubjectCache,
};
use engine_tls::TlsClientConfig;

#[allow(deprecated)]
use crate::credential_hosts::CredentialHosts;
use crate::{
    CalDavError, CalDavProvider, CardDavProvider, TalkMeetings, carddav_ops::AddressBookHome,
    credential_scope::ScopeSnapshot, dav_client::DavClient, discovery::CalendarHome,
    provider::Start,
};

/// How to reach one DAV server, whoever signs in to it.
#[derive(Clone)]
pub struct DavEndpointConfig {
    pub(crate) base_url: String,
    pub(crate) tls: TlsClientConfig,
    pub(crate) retry: engine_http::RetryConfig,
    pub(crate) user_agent: engine_http::UserAgent,
    pub(crate) connect_observer: Option<Arc<dyn ConnectObserver>>,
    #[allow(deprecated)]
    pub(crate) credential_hosts: Option<Arc<dyn CredentialHosts>>,
    pub(crate) limits: EndpointLimits,
}

impl core::fmt::Debug for DavEndpointConfig {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("DavEndpointConfig")
            .field("base_url", &self.base_url)
            .field("user_agent", &self.user_agent)
            .finish_non_exhaustive()
    }
}

impl DavEndpointConfig {
    /// The server at `base_url`, naming `user_agent` in every request.
    #[must_use]
    pub fn new(base_url: impl Into<String>, user_agent: engine_http::UserAgent) -> Self {
        Self {
            base_url: base_url.into(),
            tls: TlsClientConfig::default(),
            retry: engine_http::RetryConfig::default(),
            user_agent,
            connect_observer: None,
            credential_hosts: None,
            limits: EndpointLimits::new(),
        }
    }

    /// Sets the TLS trust policy (defaults to the hermetic bundled roots,
    /// `docs/agent-guidance/tls.md`).
    #[must_use]
    pub fn with_tls(mut self, tls: TlsClientConfig) -> Self {
        self.tls = tls;
        self
    }

    /// Sets the throttling policy. On an endpoint its gate is a template: each subject gets a
    /// gate of its own.
    #[must_use]
    pub fn with_retry(mut self, retry: engine_http::RetryConfig) -> Self {
        self.retry = retry;
        self
    }

    /// Observes the connect phase of every connection this endpoint makes
    /// ([`CalDavConfig::with_connect_observer`](crate::CalDavConfig::with_connect_observer)).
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

/// What a connection settled on, kept for the next connection of the same subject.
pub(crate) struct Discovered {
    /// CalDAV: the calendar home.
    pub(crate) calendar_home: Option<CalendarHome>,
    /// CardDAV: the address-book home.
    pub(crate) contact_home: Option<AddressBookHome>,
    /// CalDAV: whether the server schedules for itself.
    pub(crate) scheduling: Option<bool>,
    /// CardDAV: the classes the home advertised.
    pub(crate) classes: Option<Vec<String>>,
    pub(crate) scope: ScopeSnapshot,
}

/// Which discovery a kept entry answers.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) enum DiscoveryKey {
    Calendars {
        path: String,
        shared: Option<String>,
    },
    Contacts {
        path: String,
        shared: Option<String>,
    },
}

/// What the endpoint keeps for one subject.
#[derive(Default)]
pub(crate) struct SubjectDav {
    connection: Arc<ObservedConnection>,
    discovered: Mutex<HashMap<DiscoveryKey, Arc<Discovered>>>,
}

struct Shared {
    base: reqwest::Url,
    http: HttpEndpoint,
    observer: Option<Arc<dyn ConnectObserver>>,
    #[allow(deprecated)]
    credential_hosts: Option<Arc<dyn CredentialHosts>>,
    subjects: SubjectCache<SubjectDav>,
}

/// One DAV server, shared by every user of it in this process. Cheap to clone.
#[derive(Clone)]
pub struct DavEndpoint(Arc<Shared>);

impl core::fmt::Debug for DavEndpoint {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("DavEndpoint")
            .field("subjects", &self.0.subjects)
            .finish_non_exhaustive()
    }
}

impl DavEndpoint {
    /// The endpoint for the server `config` names.
    ///
    /// # Errors
    ///
    /// [`CalDavError`] on a bad base URL, or an HTTP client that cannot be built.
    pub fn new(config: DavEndpointConfig) -> Result<Self, CalDavError> {
        let base = reqwest::Url::parse(&config.base_url).map_err(|e| {
            CalDavError::protocol(format!("bad base URL {:?}: {e}", config.base_url))
        })?;
        let retry = config
            .retry
            .labelled("caldav")
            // Stalwart refuses a request over its concurrency cap with a `400`, which the
            // shared status rule reads as a request defect. See `DavThrottles`.
            .classifying(Arc::new(crate::throttle::DavThrottles));
        let http = HttpEndpoint::new(
            &config.tls,
            &config.user_agent,
            base.clone(),
            retry,
            config.limits,
        )?;
        Ok(Self(Arc::new(Shared {
            base,
            http,
            observer: config.connect_observer,
            credential_hosts: config.credential_hosts,
            subjects: SubjectCache::new(config.limits),
        })))
    }

    /// The handle for `source`'s subject. No I/O.
    #[must_use]
    pub fn bind(&self, source: Arc<dyn CredentialSource>) -> DavBinding {
        DavBinding {
            endpoint: self.clone(),
            source,
            gate: None,
        }
    }

    /// Forgets everything kept for `subject` (sign-out).
    pub fn forget(&self, subject: &CredentialSubject) {
        self.0.subjects.invalidate(subject);
        self.0.http.forget(subject);
    }
}

/// One user's handle on a [`DavEndpoint`].
pub struct DavBinding {
    endpoint: DavEndpoint,
    source: Arc<dyn CredentialSource>,
    gate: Option<RequestGate>,
}

impl core::fmt::Debug for DavBinding {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("DavBinding").finish_non_exhaustive()
    }
}

impl DavBinding {
    /// Sends this user's requests through `gate` instead of the subject's own: for a host that
    /// already shares one gate across the account's providers.
    pub(crate) fn with_gate(mut self, gate: RequestGate) -> Self {
        self.gate = Some(gate);
        self
    }

    /// Connects to the calendars of the server, discovering from `discovery_path`
    /// ([`CalDavConfig::with_discovery_path`](crate::CalDavConfig::with_discovery_path)), or of
    /// the shared store `shared_account` names. Discovery is not repeated when this subject's
    /// is kept.
    ///
    /// # Errors
    ///
    /// As [`CalDavProvider::connect`].
    pub async fn connect_calendars(
        self,
        discovery_path: &str,
        shared_account: Option<&SharedAccountId>,
    ) -> Result<CalDavProvider, CalDavError> {
        let key = DiscoveryKey::Calendars {
            path: discovery_path.to_owned(),
            shared: shared_account.map(|handle| handle.as_str().to_owned()),
        };
        let state = self.state();
        let known = Self::recall(&state, &key);
        let client = self.client_for(&state);
        if let Some(known) = &known {
            client.restore_scope(&known.scope);
        }
        let observer = self.endpoint.0.observer.clone();
        let observer = observer
            .as_deref()
            .unwrap_or(&engine_provider::IgnoreConnectSteps);
        let (provider, settled) = CalDavProvider::establish(
            Box::new(client),
            shared_account.map_or(Start::Discover(discovery_path), |handle| {
                Start::Shared(handle.as_str())
            }),
            known.as_deref(),
            observer,
        )
        .await?;
        Self::remember(&state, key, settled, provider.executor.scope_snapshot());
        Ok(provider)
    }

    /// Connects to the address book `address_book` of the server, discovering from
    /// `discovery_path`, or of the shared store `shared_account` names. Discovery is not repeated
    /// when this subject's is kept.
    ///
    /// # Errors
    ///
    /// As [`CardDavProvider::connect`].
    pub async fn connect_contacts(
        self,
        discovery_path: &str,
        address_book: &str,
        shared_account: Option<&SharedAccountId>,
    ) -> Result<CardDavProvider, CalDavError> {
        let key = DiscoveryKey::Contacts {
            path: discovery_path.to_owned(),
            shared: shared_account.map(|handle| handle.as_str().to_owned()),
        };
        let state = self.state();
        let known = Self::recall(&state, &key);
        let client = self.client_for(&state);
        if let Some(known) = &known {
            client.restore_scope(&known.scope);
        }
        let observer = self.endpoint.0.observer.clone();
        let observer = observer
            .as_deref()
            .unwrap_or(&engine_provider::IgnoreConnectSteps);
        let (provider, settled) = CardDavProvider::establish(
            Box::new(client),
            shared_account.map_or(Start::Discover(discovery_path), |handle| {
                Start::Shared(handle.as_str())
            }),
            address_book,
            known.as_deref(),
            observer,
        )
        .await?;
        Self::remember(&state, key, settled, provider.executor.scope_snapshot());
        Ok(provider)
    }

    /// Talk meetings on the endpoint's own server, signed in as this user.
    ///
    /// # Errors
    ///
    /// `InvalidState` for a `server` that is not the endpoint's configured origin: its client
    /// was built for that origin's plaintext rule.
    pub fn talk(self, server: &str) -> ProviderResult<TalkMeetings> {
        TalkMeetings::on(self.http(), server)
    }

    /// The kept discovery for `key`, if this subject has one.
    fn recall(state: &SubjectDav, key: &DiscoveryKey) -> Option<Arc<Discovered>> {
        state
            .discovered
            .lock()
            .expect("discovery lock")
            .get(key)
            .cloned()
    }

    /// Keeps what a connection settled on.
    fn remember(
        state: &SubjectDav,
        key: DiscoveryKey,
        settled: Settled,
        scope: Option<ScopeSnapshot>,
    ) {
        let discovered = Arc::new(Discovered {
            calendar_home: settled.calendar_home,
            contact_home: settled.contact_home,
            scheduling: settled.scheduling,
            classes: settled.classes,
            scope: scope.unwrap_or_default(),
        });
        state
            .discovered
            .lock()
            .expect("discovery lock")
            .insert(key, discovered);
    }

    fn state(&self) -> Arc<SubjectDav> {
        self.endpoint
            .0
            .subjects
            .get_or_insert_with(self.source.subject(), SubjectDav::default)
    }

    fn http(&self) -> engine_http::AuthenticatedClient {
        let http = &self.endpoint.0.http;
        match &self.gate {
            Some(gate) => http.bind_gated(Arc::clone(&self.source), gate.clone()),
            None => http.bind(Arc::clone(&self.source)),
        }
    }

    /// The transport for this user.
    pub(crate) fn client(&self) -> DavClient {
        self.client_for(&self.state())
    }

    /// The transport for this user over `state`, the one entry a whole connect works from: a
    /// connect that goes stale midway keeps writing to its own copy, never to a newer entry.
    fn client_for(&self, state: &Arc<SubjectDav>) -> DavClient {
        let shared = &self.endpoint.0;
        let staleness = Staleness {
            endpoint: self.endpoint.clone(),
            subject: self.source.subject().clone(),
            state: Arc::clone(state),
        };
        DavClient::from_parts(
            self.http(),
            shared.base.clone(),
            Arc::clone(&state.connection),
            Some(staleness),
        )
        .with_credential_hosts(shared.credential_hosts.clone())
    }
}

/// What a connect settled on, before it is kept.
pub(crate) struct Settled {
    pub(crate) calendar_home: Option<CalendarHome>,
    pub(crate) contact_home: Option<AddressBookHome>,
    pub(crate) scheduling: Option<bool>,
    pub(crate) classes: Option<Vec<String>>,
}

/// How a connected client tells its endpoint that what it kept is stale.
pub(crate) struct Staleness {
    endpoint: DavEndpoint,
    subject: CredentialSubject,
    state: Arc<SubjectDav>,
}

impl Staleness {
    /// Drops this subject's kept discovery, unless a newer entry has replaced the one this
    /// client was built from. Other subjects are never touched.
    pub(crate) fn mark(&self) {
        self.endpoint
            .0
            .subjects
            .invalidate_if_current(&self.subject, &self.state);
    }
}
