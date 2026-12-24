//! [`ImapAccount`] — the one handle per account that every folder's provider and watcher share.
//!
//! An [`ImapProvider`] is bound to one mailbox, because IMAP's sync state is per folder, and a
//! host builds one per folder it syncs. What must *not* be per folder is the socket: an account
//! whose providers each dialled their own holds one connection per folder whether it is syncing
//! or idle, and re-dials all of them at once every time the network drops (see
//! [`crate::pool`] for why a server's limit cannot be discovered, only avoided).
//!
//! So connecting is split in two. [`ImapAccount::connect`] dials once — which is what proves the
//! credentials and reads the server's capabilities — and keeps that connection in the account's
//! pool. [`ImapAccount::provider`] and [`ImapAccount::watch`] then hand out folder-bound views
//! that borrow from the pool, so however many folders a host binds, the account's sockets stay
//! under one budget.

use std::{
    sync::{Arc, OnceLock},
    time::Duration,
};

use engine_core::ids::{MailboxId, SharedAccountId};
#[cfg(test)]
use engine_provider::TlsVersion;
use engine_provider::{
    Capabilities, ConnectionInfo, CredentialSubject, MessageDetail, ProviderResult, ReportControls,
    ReportEvidence, ReportVerdicts, SharedAccounts,
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
};
use tokio_rustls::{TlsConnector, client::TlsStream};

#[cfg(test)]
use crate::pool::{DEFAULT_MAX_CONNECTIONS, Dial, VALIDATE_AFTER_REST};
use crate::{
    capability::Extension,
    config::ImapConfig,
    endpoint::{ImapEndpoint, ImapLimits},
    error::ImapError,
    filing::SmtpSender,
    gmail::GmailMail,
    mail_search::{MailSearch, Offers},
    managesieve::Sieve,
    pool::ImapPool,
    provider::ImapProvider,
    store::Namespaces,
    transport::Connection,
    watch::ImapWatcher,
};

/// One IMAP account: its pool of authenticated connections, and what every folder's provider
/// needs to know about the server.
///
/// Build **one per account** and bind every folder through it. Two `ImapAccount`s for the same
/// account are two budgets, which is the bug this type exists to prevent. A mail store shared
/// with the credential is no exception: it is opened by the same login, so it is reached
/// through [`with_shared_account`](Self::with_shared_account), which spends the same budget.
pub struct ImapAccount<S> {
    pool: Arc<ImapPool<S>>,
    /// Shared by every provider this account binds; each send dials its own SMTP connection.
    smtp: Option<Arc<SmtpSender>>,
    /// The sync-depth floor from `ImapConfig::with_since`, handed to every provider.
    since: Option<time::Date>,
    /// How much of each message every listing reads
    /// ([`with_message_detail`](Self::with_message_detail)).
    detail: MessageDetail,
    /// The capabilities and TLS version the first connection negotiated. Every connection in
    /// the pool dials the same server as the same user, so this describes all of them.
    connection_info: ConnectionInfo,
    /// The shared mail store this account's providers cover, or `None` for the credential's
    /// own (`with_shared_account`).
    shared_account: Option<SharedAccountId>,
    /// The server's `NAMESPACE` answer, learned the first time a provider needs it
    /// (`crate::folders`) and kept for every provider of the login, whichever store it covers.
    namespaces: Arc<OnceLock<Namespaces>>,
    /// What the first session offered: Gmail's `X-GM-EXT-1`, a server search.
    offers: Offers,
    /// The account's rules and reply over ManageSieve, where configured; what it offers is what
    /// its probe found (`crate::managesieve::reach`).
    sieve: Option<Arc<dyn Sieve>>,
    /// Who the account's source signs in as, which every connection in the pool presents.
    pub(crate) subject: CredentialSubject,
}

impl<S> core::fmt::Debug for ImapAccount<S> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ImapAccount")
            .field("pool", &self.pool)
            .field("since", &self.since)
            .field("connection_info", &self.connection_info)
            .field("shared_account", &self.shared_account)
            .finish_non_exhaustive()
    }
}

impl ImapAccount<TlsStream<TcpStream>> {
    /// Connects over TLS (implicit or STARTTLS, per the config) and authenticates with the
    /// [`Credential`](engine_provider::Credential) the config's source gives: a password, an
    /// OAuth 2.0 access token, or an administrator's password acting as another account
    /// ([`Credential::ActingAs`](engine_provider::Credential::ActingAs), read its warning
    /// first). This proves the credential and reads the server's capabilities, and the
    /// connection is kept for the first folder that needs one. Every later connection the
    /// account opens must sign in as the same account, the one whose mailbox this one opened.
    ///
    /// The `connector` carries the host's trust policy — the library never bakes in a root
    /// store, so a mobile host (or the self-signed test fixture) injects its own
    /// (`docs/agent-guidance/imap-smtp.md`). Every later connection the account dials uses it
    /// too, and reports through the config's connect observer, so a host sees each socket the
    /// account opens.
    ///
    /// This is [`ImapEndpoint`](crate::ImapEndpoint) with no ceiling of its own and one bind: a
    /// host serving many users builds the endpoint once and binds each user to it.
    ///
    /// # Errors
    ///
    /// [`ImapError`] on a TCP/TLS/authentication failure or a bad server name.
    pub async fn connect(config: &ImapConfig, connector: TlsConnector) -> Result<Self, ImapError> {
        ImapEndpoint::new(connector, ImapLimits::unbounded())
            .bind(config.clone())
            .connect()
            .await
    }
}

impl<S> ImapAccount<S> {
    /// Builds an account around its first `connection`, advertising submission iff SMTP is
    /// configured and recording the `tls_version` the dial negotiated (`None` when the stream
    /// is not TLS — the offline mock).
    #[cfg(test)]
    fn build(
        connection: Connection<S>,
        dial: Dial<S>,
        smtp: Option<SmtpSender>,
        since: Option<time::Date>,
        tls_version: Option<TlsVersion>,
        subject: CredentialSubject,
    ) -> Self {
        let capabilities = capabilities(&connection, smtp.is_some());
        let offers = Offers::of(&connection.negotiated);
        let pool = ImapPool::new(dial, DEFAULT_MAX_CONNECTIONS, VALIDATE_AFTER_REST);
        pool.adopt(connection);
        Self::over_pool(
            pool,
            smtp.map(Arc::new),
            since,
            ConnectionInfo {
                tls_version,
                ..ConnectionInfo::new(capabilities)
            },
            offers,
            Arc::new(OnceLock::new()),
            subject,
        )
    }

    /// An account drawing from `pool`, which another connect may already have opened: what the
    /// server's first session said is `connection_info`, `gmail` and `namespaces`.
    pub(crate) fn over_pool(
        pool: Arc<ImapPool<S>>,
        smtp: Option<Arc<SmtpSender>>,
        since: Option<time::Date>,
        connection_info: ConnectionInfo,
        offers: Offers,
        namespaces: Arc<OnceLock<Namespaces>>,
        subject: CredentialSubject,
    ) -> Self {
        Self {
            pool,
            smtp,
            since,
            detail: MessageDetail::Full,
            connection_info,
            shared_account: None,
            namespaces,
            offers,
            sieve: None,
            subject,
        }
    }

    /// This account with its ManageSieve service.
    pub(crate) fn with_sieve_service(mut self, sieve: Option<Arc<dyn Sieve>>) -> Self {
        self.sieve = sieve;
        self
    }

    /// An account over an already-open, logged-in mock connection, whose pool cannot dial a
    /// second: once the one connection is spent, a call fails the way it would with no network.
    #[cfg(test)]
    pub(crate) fn offline(connection: Connection<S>, smtp: Option<SmtpSender>) -> Self
    where
        S: 'static,
    {
        let dial: Dial<S> = Arc::new(|| {
            Box::pin(async {
                Err(ImapError::Io(std::io::Error::new(
                    std::io::ErrorKind::NotConnected,
                    "an offline test account has no server to dial",
                )))
            })
        });
        Self::offline_dialling(connection, dial, smtp)
    }

    /// [`offline`](Self::offline), with a server that `dial` reaches once `connection` is spent.
    #[cfg(test)]
    pub(crate) fn offline_dialling(
        connection: Connection<S>,
        dial: Dial<S>,
        smtp: Option<SmtpSender>,
    ) -> Self
    where
        S: 'static,
    {
        // A subject of its own, as a fixed credential has.
        let fixed = engine_provider::FixedCredential::unique(engine_provider::Credential::bearer(
            "offline",
        ));
        let subject = engine_provider::CredentialSource::subject(&fixed).clone();
        Self::build(connection, dial, smtp, None, None, subject)
    }

    /// The same account, covering a mail store shared **with** the credential rather than the
    /// credential's own: `handle` is what
    /// [`list_shared_accounts`](engine_provider::Provider::list_shared_accounts) or
    /// [`resolve_shared_account`](engine_provider::Provider::resolve_shared_account) handed
    /// back — the store's path under the server's shared namespace. Dials nothing.
    ///
    /// Its providers list that store's folders alone, re-rooted so they read like any
    /// account's (its `INBOX` is the Inbox), and file a sent copy or a draft in *its* Sent and
    /// Drafts. The mailbox a provider is bound to must be one of that store's folders, from
    /// its own folder list; a host building the provider that lists folders may bind any
    /// placeholder, exactly as it does for the credential's own store.
    ///
    /// The store is opened by the same login, so it borrows from this account's pool rather
    /// than dialling a pool of its own: the server's connection limit is per login, and a
    /// second budget would spend it twice.
    #[must_use]
    pub fn with_shared_account(&self, handle: SharedAccountId) -> Self {
        Self {
            pool: Arc::clone(&self.pool),
            smtp: self.smtp.clone(),
            since: self.since,
            detail: self.detail,
            connection_info: self.connection_info,
            shared_account: Some(handle),
            namespaces: Arc::clone(&self.namespaces),
            offers: self.offers,
            sieve: self.sieve.clone(),
            subject: self.subject.clone(),
        }
    }

    /// The account's mail read as one Gmail store, when the server is Gmail: `None` unless the
    /// session advertised `X-GM-EXT-1`, and for a shared mail store, which Gmail does not
    /// offer over IMAP. Dials nothing.
    #[must_use]
    pub fn gmail(&self) -> Option<GmailMail<S>> {
        (self.offers.gmail && self.shared_account.is_none())
            .then(|| GmailMail::new(Arc::clone(&self.pool), self.subject.clone()))
    }

    /// The account's mail searched on the server, when the session offers it: `None` unless it
    /// advertised `SORT` and `ESORT` (RFC 5256, RFC 5267), `ESEARCH` (RFC 4731, in IMAP4rev2)
    /// and a non-synchronizing literal, `LITERAL+` or `LITERAL-` (RFC 7888, the second in
    /// IMAP4rev2), and for a shared mail store, whose folders this does not re-root. Dials
    /// nothing. The search reads at the account's
    /// [`message detail`](Self::with_message_detail) as it is when this is called.
    #[must_use]
    pub fn mail_search(&self) -> Option<MailSearch<S>> {
        let literals = self
            .offers
            .search
            .filter(|_| self.shared_account.is_none())?;
        Some(MailSearch::new(
            Arc::clone(&self.pool),
            self.detail,
            literals,
        ))
    }

    /// Sets how much of each message the listings of this account's providers read; see
    /// [`ImapProvider::with_message_detail`]. A [`gmail`](Self::gmail) store is asked per read
    /// ([`GmailMail::messages_at`]).
    #[must_use]
    pub fn with_message_detail(mut self, detail: MessageDetail) -> Self {
        self.detail = detail;
        self
    }

    /// A provider bound to `mailbox` for its email scope, drawing its connections from this
    /// account's pool. Dials nothing.
    #[must_use]
    pub fn provider(&self, mailbox: MailboxId) -> ImapProvider<S> {
        ImapProvider::new(
            Arc::clone(&self.pool),
            mailbox,
            self.smtp.clone(),
            self.since,
            self.connection_info,
            self.shared_account.clone(),
            Arc::clone(&self.namespaces),
        )
        .with_message_detail(self.detail)
        // A shared mail store's rules are its owner's, not this login's.
        .with_sieve(self.sieve.clone().filter(|_| self.shared_account.is_none()))
    }

    /// How many more folders this account can watch before a watch would take the last
    /// connection syncing needs. A host reads this to warn *before* offering a choice that
    /// [`watch`](Self::watch) would refuse.
    #[must_use]
    pub fn watch_headroom(&self) -> usize {
        self.pool.watch_headroom()
    }

    /// Drops every resting connection, so the next call dials fresh — for a host that has seen
    /// the network change. The sockets look open and are not, and proving that one at a time
    /// costs a timeout apiece. Connections in use finish their call and are then closed; open
    /// watches are untouched, and fail on their own when their socket does.
    pub fn invalidate(&self) {
        self.pool.invalidate();
        // A new network may reach a ManageSieve service the old one did not, or not reach it.
        if let Some(sieve) = &self.sieve {
            sieve.want_probe();
        }
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send + Sync + 'static> ImapAccount<S> {
    /// Opens a standing `IDLE` watch on `mailbox`, with the given `keepalive` (see
    /// [`DEFAULT_IDLE_KEEPALIVE`](crate::DEFAULT_IDLE_KEEPALIVE); a host value is clamped to a
    /// sane range).
    ///
    /// A watch holds its connection for as long as it lives — a connection in `IDLE` cannot
    /// serve anything else — so it spends one of the account's connections until the watcher
    /// is dropped, and the rest of the budget syncs.
    ///
    /// # Errors
    ///
    /// [`FailureClass::InvalidState`](engine_core::error::FailureClass::InvalidState) when the
    /// server does not advertise `IDLE`, or when this watch would leave the account no
    /// connection to sync with ([`watch_headroom`](Self::watch_headroom) is `0`) — either way,
    /// the host should poll this folder instead. The classified dial or `EXAMINE` failure
    /// otherwise.
    pub async fn watch(
        &self,
        mailbox: MailboxId,
        keepalive: Duration,
    ) -> ProviderResult<ImapWatcher<S>> {
        let (connection, lease) = self.pool.reserve_watch().await?;
        let watcher = ImapWatcher::start(connection, mailbox, keepalive).await?;
        Ok(watcher.with_lease(lease))
    }
}

/// What every provider of an account advertises: the mail surface every IMAP session has,
/// submission when SMTP is configured, and push when the server offers `IDLE`.
pub(crate) fn capabilities<S>(connection: &Connection<S>, smtp: bool) -> Capabilities {
    // Mail writes (`UID STORE`/`MOVE`/`EXPUNGE`) and body fetch (`UID FETCH BODY.PEEK[]`) need
    // no extra config — every IMAP session can issue them — so those capabilities are
    // unconditional, unlike submission which depends on a configured SMTP transport.
    let mut capabilities = Capabilities::none()
        // Every changing command goes out through `transport_write` or `transport_append`.
        .with_changes_recorded()
        .with_mail()
        .with_mail_writes()
        // All three registered keywords are expressible; whether the *server* stores them is a
        // per-mailbox fact (`PERMANENTFLAGS`, `crate::permanent`) that only a `SELECT` can answer,
        // so the report path checks it per call and refuses rather than writing a flag the server
        // discards (`crate::report`). The evidence is `Convention`: IMAP has no way to say
        // whether anything trained on the keyword.
        .with_mail_report(ReportControls {
            verdicts: ReportVerdicts::all(),
            evidence: ReportEvidence::Convention,
        })
        .with_message_source()
        // Storing a draft is an `APPEND`, so it needs nothing submission needs: an account with
        // no SMTP transport configured can still keep drafts.
        .with_mail_drafts()
        // On the draft's own `APPEND`; a Drafts folder that allows no new keywords gets the
        // draft without them, and the receipt says so (`crate::place`).
        .with_draft_keywords()
        // `CREATE`/`RENAME`/`DELETE` are base protocol on both dialects.
        .with_mailbox_writes()
        // `UID SEARCH UID 1:n SINCE … BEFORE …` is base protocol, so a widening fetches only the
        // folder's older mail and keeps its cursor (`crate::band`).
        .with_band_widening();
    if smtp {
        // Both submission capabilities ride the same SMTP transport: the assembler
        // (`engine-rfc5322`) builds the whole message, so this adapter owns every
        // `Content-Type` parameter — including the `method=` that makes an iTIP object a
        // scheduling message rather than a calendar file (RFC 6047 §2.4). Contrast JMAP, which
        // hands the server a body structure and cannot.
        capabilities = capabilities
            .with_submission()
            .with_scheduling_submission()
            // Asked for on the `APPEND` that files the copy; a folder that allows no new
            // keywords gets the copy without them, and the receipt says so (`place.rs`).
            .with_sent_copy_keywords();
    }
    // Push (`IDLE`, RFC 2177) is gated on the server advertising it post-auth, so a host knows
    // whether to offer an "as it comes in" strategy or fall back to polling.
    if connection.idle_available() {
        capabilities = capabilities.with_idle();
    }
    // A new folder can be given a role only where the server advertises `CREATE-SPECIAL-USE`
    // and roles can be read back (`Negotiated::may_create_with_role`).
    if connection.negotiated.may_create_with_role() {
        capabilities = capabilities.with_mailbox_create_role();
    }
    // Shares are listable where the server can say whose mail is whose (`NAMESPACE`) and can
    // grant access at all (`ACL`, RFC 4314 — how one IMAP user shares with another). Gmail and
    // Outlook.com advertise `NAMESPACE` alone; claiming a list there would offer a picker that
    // can never fill. Unlike the folder list, this is read off the negotiation, so it costs no
    // command (`crate::folders`).
    if connection.negotiated.has(Extension::Namespace) && connection.negotiated.has(Extension::Acl)
    {
        capabilities = capabilities.with_shared_accounts(SharedAccounts::Enumerable);
    }
    capabilities
}

#[cfg(test)]
#[path = "account_tests.rs"]
mod tests;
