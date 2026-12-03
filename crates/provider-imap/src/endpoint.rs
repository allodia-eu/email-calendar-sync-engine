//! [`ImapEndpoint`]: IMAP for many users in one process (`docs/design/credential-source.md`,
//! "Direct host").
//!
//! An IMAP socket is authenticated, so what an endpoint shares is not connections but the
//! [registry](crate::registry) of pools: one per server and [`CredentialSubject`], each with the
//! per-subject ceiling, all under one process-wide ceiling on sockets, with idle pools forgotten.
//! [`bind`](ImapEndpoint::bind) takes the user's config (the server, the source, SMTP,
//! ManageSieve) and [`ImapBinding::connect`] gives the account: the subject's pool when there is
//! one (no dial, no `LOGIN`), otherwise a first connection that proves the credential.
//!
//! A pool dials with the subject's **latest** source: every bind hands the pool the source it
//! was bound with, so a connection dialled an hour later presents what the host answers now,
//! not what the first bind carried. The pool still remembers the account its first sign-in
//! named and refuses a credential naming another ([`PresentedIdentity`]), so a host bug that
//! gives one subject another user's credential fails the dial rather than crossing accounts.
//!
//! [`ImapAccount::connect`] is this path too: an endpoint with no ceiling of its own and one
//! bind.

use std::sync::{Arc, Mutex, OnceLock, Weak};

use async_trait::async_trait;
use engine_provider::{
    ConnectionInfo, Credential, CredentialProtocol, CredentialRequest, CredentialSource,
    CredentialSubject, Origin, ProviderError,
};
use tokio::net::TcpStream;
use tokio_rustls::{TlsConnector, client::TlsStream};

pub use crate::registry::ImapLimits;
use crate::{
    ImapAccount, ImapConfig, ImapError,
    account::capabilities,
    capability::Extension,
    credentials::{PresentedIdentity, sign_in, with_credential},
    dial::connect_session,
    filing::resolve_smtp,
    managesieve::{Sieve, service::ManageSieve},
    pool::{Dial, ImapPool, VALIDATE_AFTER_REST, other::Budget},
    registry::{PoolKey, Registry},
    store::Namespaces,
};

type Tls = TlsStream<TcpStream>;

/// The account's ManageSieve service, set once the account's first connection is up, for the
/// dials after it to probe again where it wants that. Weak: the service spends from the pool
/// whose dial holds this, and must end with the account's providers, its probe with it.
type SieveSlot = Arc<Mutex<Weak<ManageSieve<Tls>>>>;

/// What the first session of a pool said, which every later bind of it reuses.
#[derive(Clone)]
struct Kept {
    /// With and without an SMTP transport configured.
    info: [ConnectionInfo; 2],
    gmail: bool,
    namespaces: Arc<OnceLock<Namespaces>>,
    latest: Arc<LatestSource>,
    presented: Arc<PresentedIdentity>,
    sieve: SieveSlot,
}

/// A source that answers as the source most recently bound, so a pool dialling long after its
/// first bind presents what the host answers now.
#[derive(Debug)]
struct LatestSource {
    subject: CredentialSubject,
    current: Mutex<Arc<dyn CredentialSource>>,
}

impl LatestSource {
    fn current(&self) -> Arc<dyn CredentialSource> {
        Arc::clone(&self.current.lock().expect("latest source lock"))
    }

    fn set(&self, source: Arc<dyn CredentialSource>) {
        *self.current.lock().expect("latest source lock") = source;
    }
}

#[async_trait]
impl CredentialSource for LatestSource {
    fn subject(&self) -> &CredentialSubject {
        &self.subject
    }

    fn permits(&self, origin: &Origin) -> bool {
        self.current().permits(origin)
    }

    async fn credential(
        &self,
        request: &CredentialRequest<'_>,
    ) -> Result<Credential, ProviderError> {
        self.current().credential(request).await
    }

    async fn replace(
        &self,
        refused: &Credential,
        request: &CredentialRequest<'_>,
    ) -> Result<Option<Credential>, ProviderError> {
        self.current().replace(refused, request).await
    }
}

/// IMAP for many users in one process. Cheap to clone.
#[derive(Clone)]
pub struct ImapEndpoint {
    connector: TlsConnector,
    limits: ImapLimits,
    registry: Arc<Registry<Tls, Kept>>,
}

impl core::fmt::Debug for ImapEndpoint {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ImapEndpoint")
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}

impl ImapEndpoint {
    /// An endpoint whose connections trust per `connector` (the host's trust policy,
    /// `docs/agent-guidance/imap-smtp.md`), under `limits`.
    #[must_use]
    pub fn new(connector: TlsConnector, limits: ImapLimits) -> Self {
        Self {
            connector,
            limits,
            registry: Registry::new(limits),
        }
    }

    /// The handle for the user `config` describes. No I/O.
    #[must_use]
    pub fn bind(&self, config: ImapConfig) -> ImapBinding {
        ImapBinding {
            endpoint: self.clone(),
            config,
        }
    }

    #[cfg(test)]
    fn pools(&self) -> usize {
        self.registry.len()
    }

    /// Forgets the pools of `subject` (sign-out). Accounts holding one finish normally.
    pub fn forget(&self, subject: &CredentialSubject) {
        self.registry.forget(subject);
    }
}

/// One user's handle on an [`ImapEndpoint`].
pub struct ImapBinding {
    endpoint: ImapEndpoint,
    config: ImapConfig,
}

impl core::fmt::Debug for ImapBinding {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ImapBinding")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl ImapBinding {
    /// The account: the subject's pool when the endpoint has one (nothing is dialled), else a
    /// first connection that proves the credential and reads the server's capabilities, kept in
    /// a new pool. Every connection of the pool signs in as the account its first one did.
    ///
    /// **A subject names one login on one server.** A bind of a subject that has a pool takes
    /// the pool as it is: the dial settings, connect observer and ManageSieve reach are the
    /// ones the first bind gave, and only the source (asked on every later dial) and the SMTP
    /// transport (this account's own) come from this bind. Its source is asked for a
    /// credential first, and one that names another account than the pool signs in as fails
    /// with `InvalidState` before anything is handed over. A server or security setting that
    /// differs makes another pool.
    ///
    /// # Errors
    ///
    /// [`ImapError`] on a TCP/TLS/authentication failure or a bad server name; `Retryable`
    /// when the endpoint's socket ceiling stays full for the dial deadline.
    pub async fn connect(self) -> Result<ImapAccount<Tls>, ImapError> {
        let Self { endpoint, config } = self;
        let registry = &endpoint.registry;
        let subject = config.credentials.subject().clone();
        let key = PoolKey::new(&config.addr, &config.server_name, config.security, &subject);
        let smtp = config
            .smtp
            .as_ref()
            .map(|settings| Arc::new(resolve_smtp(settings, &endpoint.connector, &config)));
        let with_smtp = usize::from(smtp.is_some());
        let (pool, kept) = if let Some((pool, kept)) = registry.get(&key) {
            // The pool's sockets are signed in as one account: a source that now answers for
            // another gets no account over them, and is not the one later dials ask.
            let source = Arc::clone(&config.credentials);
            with_credential(
                source.as_ref(),
                CredentialProtocol::Imap,
                &config.origin(),
                |credential| {
                    // As the dial does: a credential IMAP cannot present is that, not another
                    // account.
                    let checked = sign_in(&credential).and_then(|_| {
                        kept.presented
                            .check(credential.authorization_identity().unwrap_or_default())
                    });
                    async move { checked }
                },
            )
            .await?;
            kept.latest.set(source);
            (pool, kept)
        } else {
            endpoint.first_session(&key, &config).await?
        };
        let account = ImapAccount::over_pool(
            Arc::clone(&pool),
            smtp,
            config.since,
            kept.info[with_smtp],
            kept.gmail,
            Arc::clone(&kept.namespaces),
            subject,
        );
        // ManageSieve is probed in the background, so the connect never waits for it
        // (`crate::managesieve::reach`). A service a provider still holds is shared.
        let sieve = {
            let mut slot = kept.sieve.lock().expect("sieve slot lock");
            match slot.upgrade() {
                Some(sieve) => Some(sieve),
                None => {
                    crate::managesieve::reach(&config, &endpoint.connector, pool as Arc<dyn Budget>)
                        .inspect(|sieve| *slot = Arc::downgrade(sieve))
                }
            }
        };
        Ok(account.with_sieve_service(sieve.map(|sieve| sieve as Arc<dyn Sieve>)))
    }
}

impl ImapEndpoint {
    /// Opens a subject's first connection and keeps its pool: the dial that proves the
    /// credential and reads what every later bind of the pool reuses.
    async fn first_session(
        &self,
        key: &PoolKey,
        config: &ImapConfig,
    ) -> Result<(Arc<ImapPool<Tls>>, Kept), ImapError> {
        let latest = Arc::new(LatestSource {
            subject: config.credentials.subject().clone(),
            current: Mutex::new(Arc::clone(&config.credentials)),
        });
        let mut dialled = config.clone();
        dialled.credentials = Arc::clone(&latest) as Arc<dyn CredentialSource>;
        // One identity for every connection the pool opens, the first included.
        let presented = Arc::new(PresentedIdentity::default());
        let socket = self.registry.socket().await?;
        let (connection, tls_version) =
            connect_session(&dialled, &presented, &self.connector).await?;
        let connection = connection.holding(socket);
        let info = |smtp| ConnectionInfo {
            tls_version,
            ..ConnectionInfo::new(capabilities(&connection, smtp))
        };
        let sieve: SieveSlot = Arc::default();
        let kept = Kept {
            info: [info(false), info(true)],
            gmail: connection.negotiated.has(Extension::XGmExt1),
            namespaces: Arc::new(OnceLock::new()),
            latest,
            presented: Arc::clone(&presented),
            sieve: Arc::clone(&sieve),
        };
        let dial = self.dial(dialled, Arc::clone(&presented), sieve);
        let pool = ImapPool::new(dial, self.limits.per_subject(), VALIDATE_AFTER_REST);
        pool.adopt(connection);
        let ours = Arc::clone(&pool);
        let (pool, kept) = self.registry.put(key.clone(), pool, kept);
        // Two first binds raced and the other one's pool was kept: this bind's credential must
        // name the account that pool signs in as, as a bind that found it would be checked.
        if !Arc::ptr_eq(&pool, &ours) {
            kept.presented.check_against(&presented)?;
        }
        Ok((pool, kept))
    }

    /// The pool's dial: the same TCP, TLS and authentication sequence as the first connection,
    /// from the same config, on a socket of the endpoint's ceiling. Each dial asks the subject's
    /// latest source afresh, so a connection opened an hour after the first presents a token
    /// that is valid then, and every one signs in as the account the first connection signed in
    /// as (`presented`). Where the account's ManageSieve service wants another probe, the dial
    /// starts one in the background and does not wait for it (`ManageSieve::reprobe`).
    fn dial(
        &self,
        config: ImapConfig,
        presented: Arc<PresentedIdentity>,
        sieve: SieveSlot,
    ) -> Dial<Tls> {
        let config = Arc::new(config);
        let connector = self.connector.clone();
        let sockets = self.registry.sockets();
        Arc::new(move || {
            let config = Arc::clone(&config);
            let presented = Arc::clone(&presented);
            let connector = connector.clone();
            let sieve = Arc::clone(&sieve);
            let sockets = sockets.clone();
            Box::pin(async move {
                if let Some(sieve) = sieve.lock().expect("sieve slot lock").upgrade() {
                    sieve.reprobe();
                }
                let socket = sockets.acquire().await?;
                connect_session(&config, &presented, &connector)
                    .await
                    .map(|(connection, _tls_version)| connection.holding(socket))
            })
        })
    }
}

#[cfg(test)]
#[path = "endpoint_tests.rs"]
mod tests;
