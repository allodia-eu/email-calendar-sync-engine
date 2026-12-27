//! [`ImapConfig`] — how to dial an IMAP account, and (optionally) how to submit over
//! SMTP.
//!
//! Split out of `provider` so that file stays under the size limit. The fields are
//! `pub(crate)`: `provider` reads them to dial, and `watch` hands the same config to
//! the shared [`connect_session`](crate::dial::connect_session) so a watcher's
//! dedicated connection is built exactly like the sync one.

use std::sync::Arc;

use engine_provider::{ConnectObserver, Credential, CredentialSource, FixedCredential, Origin};

use crate::managesieve::dial::SieveEndpoint;

/// How the IMAP session is secured: TLS from the first byte (port 993), or a
/// cleartext connection upgraded in place with `STARTTLS` (port 143). Both present
/// the config's TLS server name for the handshake; the difference is only *when* the
/// handshake runs (`docs/agent-guidance/imap-smtp.md`).
///
/// Public because [`probe_imap_auth`](crate::probe_imap_auth) and
/// [`probe_smtp_auth`](crate::probe_smtp_auth) take it: a probe runs before there is a
/// credential, so it has no [`ImapConfig`] to read it off. It names the submission
/// transport too, as the rest of this crate's SMTP surface does
/// ([`ImapConfig::with_smtp_starttls`]): the two secured shapes are identical on both
/// protocols, and a second enum for them would only make them look different.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
// A host constructs these two and passes them to a probe; it has no reason to match
// exhaustively on one, and this crate has every reason to be able to add a third
// transport (a server needing something neither shape covers) without that being a
// breaking change. Matches the neighbouring `AuthOffer`, which is `#[non_exhaustive]`
// for the same reason: both cross the public boundary as *descriptions of a server*,
// and servers grow shapes we did not anticipate.
#[non_exhaustive]
pub enum ImapSecurity {
    /// Implicit TLS: the socket is TLS-wrapped before the greeting (port 993).
    ImplicitTls,
    /// STARTTLS: connect in the clear, negotiate the TLS upgrade, then log in
    /// (port 143). Credentials never cross the wire before the upgrade.
    StartTls,
}

/// How SMTP submission is secured. Plaintext is the fixture's local MX (port 25, no
/// auth); the two TLS modes carry the `server_name` presented to the handshake and
/// authenticate with `AUTH PLAIN` — only ever over the established TLS.
#[derive(Clone)]
pub(crate) enum SmtpSecurity {
    /// Plaintext, no auth — an MX that accepts local mail (Stalwart's port 25).
    Plaintext,
    /// Implicit TLS from the first byte (port 465), then `AUTH PLAIN`.
    ImplicitTls { server_name: String },
    /// Cleartext connect upgraded with `STARTTLS` (port 587), then `AUTH PLAIN`.
    StartTls { server_name: String },
}

/// SMTP submission settings captured at config time: the address and how the
/// connection is secured ([`SmtpSecurity`]).
#[derive(Clone)]
pub(crate) struct SmtpSettings {
    pub(crate) addr: String,
    pub(crate) security: SmtpSecurity,
}

/// How to connect an [`ImapAccount`](crate::ImapAccount): the address, the TLS server name,
/// and the [`CredentialSource`] every dial and submission asks. `Debug` prints neither the
/// secret nor the username (`north-star.md` security).
#[derive(Clone)]
pub struct ImapConfig {
    pub(crate) addr: String,
    pub(crate) server_name: String,
    pub(crate) credentials: Arc<dyn CredentialSource>,
    pub(crate) security: ImapSecurity,
    pub(crate) smtp: Option<SmtpSettings>,
    pub(crate) managesieve: Option<SieveEndpoint>,
    pub(crate) since: Option<time::Date>,
    pub(crate) connect_observer: Option<Arc<dyn ConnectObserver>>,
}

impl ImapConfig {
    /// Configures an implicit-TLS IMAP connection to `addr` (`host:port`),
    /// presenting `server_name` for TLS (SNI/cert name; may differ from a loopback
    /// `addr`) and authenticating with `credential`, which never changes: a password
    /// ([`Credential::password`]) or an OAuth 2.0 access token issued for the account
    /// ([`Credential::bearer_for`]). It signs in under a subject of its own
    /// ([`FixedCredential::unique`]).
    #[must_use]
    pub fn new(
        addr: impl Into<String>,
        server_name: impl Into<String>,
        credential: Credential,
    ) -> Self {
        Self::from_credential_source(
            addr,
            server_name,
            Arc::new(FixedCredential::unique(credential)),
        )
    }

    /// [`new`](Self::new), with the credential asked of `source` on every dial and every
    /// submission rather than fixed: what an account signing in with OAuth needs, since its pool
    /// keeps dialling long after the token it connected with has expired. A refused credential
    /// is replaced once ([`CredentialSource::replace`]).
    #[must_use]
    pub fn from_credential_source(
        addr: impl Into<String>,
        server_name: impl Into<String>,
        source: Arc<dyn CredentialSource>,
    ) -> Self {
        Self {
            addr: addr.into(),
            server_name: server_name.into(),
            credentials: source,
            security: ImapSecurity::ImplicitTls,
            smtp: None,
            managesieve: None,
            since: None,
            connect_observer: None,
        }
    }

    /// Secures the IMAP session with **STARTTLS** (port 143) instead of implicit TLS:
    /// the client connects in the clear, then upgrades the socket to TLS with the
    /// injected connector before logging in, so credentials never cross the wire
    /// unencrypted. The connect **fails** if the server does not advertise `STARTTLS`
    /// (no silent downgrade). [`server_name`](Self::new) is presented to the handshake
    /// exactly as for implicit TLS.
    #[must_use]
    pub fn with_starttls(mut self) -> Self {
        self.security = ImapSecurity::StartTls;
        self
    }

    /// Bounds `sync_email` and `stream_email` to messages delivered on or after `since`, where
    /// their caller asks for no window. The feed the sync layer reads (`Provider::mail_feed`)
    /// takes the window of the pass alone, so a sync is bounded there. A snapshot then fetches
    /// only mail within the window, so a large mailbox syncs just recent messages, via `UID SEARCH
    /// SINCE` to find the window floor. With no cutoff (the default) the whole mailbox syncs. A
    /// delta is already bounded to new arrivals, so the window never narrows it.
    #[must_use]
    pub fn with_since(mut self, since: time::Date) -> Self {
        self.since = Some(since);
        self
    }

    /// Enables **plaintext** SMTP submission via `smtp_addr` (`host:port`), with no
    /// authentication — for an MX that accepts local mail (the Stalwart fixture's
    /// port 25). Without any SMTP config the provider advertises no submission
    /// capability and [`submit_email`](engine_provider::Provider::submit_email) is
    /// rejected.
    #[must_use]
    pub fn with_smtp(mut self, smtp_addr: impl Into<String>) -> Self {
        self.smtp = Some(SmtpSettings {
            addr: smtp_addr.into(),
            security: SmtpSecurity::Plaintext,
        });
        self
    }

    /// Enables **implicit-TLS** SMTP submission via `smtp_addr` (`host:port`,
    /// typically `:465`), authenticating with `AUTH PLAIN` using the account
    /// credentials. The injected TLS connector (from
    /// [`ImapAccount::connect`](crate::ImapAccount::connect)) secures the
    /// connection from the first byte, presenting `server_name`.
    #[must_use]
    pub fn with_smtp_tls(
        mut self,
        smtp_addr: impl Into<String>,
        server_name: impl Into<String>,
    ) -> Self {
        self.smtp = Some(SmtpSettings {
            addr: smtp_addr.into(),
            security: SmtpSecurity::ImplicitTls {
                server_name: server_name.into(),
            },
        });
        self
    }

    /// Enables **STARTTLS** SMTP submission via `smtp_addr` (`host:port`, typically
    /// `:587`): the client connects in the clear, `EHLO`s, upgrades the socket with
    /// `STARTTLS`, re-`EHLO`s over TLS, and only then authenticates with `AUTH PLAIN`.
    /// The submission **fails** if the server does not advertise `STARTTLS` (no
    /// cleartext auth). The injected TLS connector presents `server_name`.
    #[must_use]
    pub fn with_smtp_starttls(
        mut self,
        smtp_addr: impl Into<String>,
        server_name: impl Into<String>,
    ) -> Self {
        self.smtp = Some(SmtpSettings {
            addr: smtp_addr.into(),
            security: SmtpSecurity::StartTls {
                server_name: server_name.into(),
            },
        });
        self
    }

    /// Reaches the account's mail rules and out-of-office reply over **ManageSieve** (RFC 5804)
    /// at `addr` (`host:port`, typically `:4190`), presenting `server_name` for TLS and for an
    /// `OAUTHBEARER` sign-in. The session is upgraded with `STARTTLS`, the protocol's one
    /// transport, before anything is signed in; a server that does not offer it is not used.
    ///
    /// Once the account has connected, the service's greeting is read in the background, under a
    /// deadline of its own (10 s), so the mail never waits for it. Every provider of the account
    /// (not a shared store's) offers [`mail_rules`](engine_provider::Provider::mail_rules) and
    /// [`vacation`](engine_provider::Provider::vacation) while the first probe runs, each call
    /// waiting for it; once it succeeded, the rules, and the reply where the server lists
    /// `vacation`; once it failed, neither, and a call made meanwhile answers `Retryable` where
    /// the probe got no answer, or
    /// [`item_unavailable`](engine_provider::ProviderError::item_unavailable) where the endpoint
    /// answered that it is no ManageSieve service. A later probe is never waited for: the offer
    /// stays what the last one found until it lands. A failure that may pass is probed again on a
    /// later dial, as any is after
    /// [`ImapAccount::invalidate`](crate::ImapAccount::invalidate). The connect observer sees
    /// [`ConnectStep::Negotiated`](engine_provider::ConnectStep::Negotiated), or
    /// [`ConnectStep::Unavailable`](engine_provider::ConnectStep::Unavailable) with the class of
    /// the failure, when the probe lands.
    ///
    /// The greeting signs nothing in, so an offer says the service answers, not that signing in
    /// will work: a credential ManageSieve does not carry
    /// ([`Credential::ActingAs`](engine_provider::Credential::ActingAs)), or a token where the
    /// server offers only `PLAIN`, fails at the first call. The credential is asked of the same
    /// source, over
    /// [`CredentialProtocol::ManageSieve`](engine_provider::CredentialProtocol::ManageSieve).
    #[must_use]
    pub fn with_managesieve(
        mut self,
        addr: impl Into<String>,
        server_name: impl Into<String>,
    ) -> Self {
        self.managesieve = Some(SieveEndpoint {
            addr: addr.into(),
            server_name: server_name.into(),
        });
        self
    }

    /// Observes the connect phase: [`ConnectStep::TlsEstablished`] once the handshake
    /// agrees a version, then [`ConnectStep::Authenticated`] once `LOGIN` succeeds.
    ///
    /// IMAP dials a known address and issues no discovery, so there is no
    /// [`Redirected`] or [`Discovered`] step. It is the one adapter that *can* report a
    /// TLS version: it owns a `tokio-rustls` stream, where the `reqwest`-backed
    /// adapters see only the peer certificate (`docs/agent-guidance/tls.md`).
    ///
    /// The observer rides on the config, so every connection the account's pool dials — for
    /// a sync, a watch, or a replacement for a dead one — is observed, not only the first.
    /// `Arc` so one host observer can be shared across the account's providers.
    ///
    /// [`ConnectStep::TlsEstablished`]: engine_provider::ConnectStep::TlsEstablished
    /// [`ConnectStep::Authenticated`]: engine_provider::ConnectStep::Authenticated
    /// [`Redirected`]: engine_provider::ConnectStep::Redirected
    /// [`Discovered`]: engine_provider::ConnectStep::Discovered
    #[must_use]
    pub fn with_connect_observer(mut self, observer: Arc<dyn ConnectObserver>) -> Self {
        self.connect_observer = Some(observer);
        self
    }

    /// The configured observer, or the no-op default — what the dial reports through.
    pub(crate) fn connect_observer(&self) -> &dyn ConnectObserver {
        self.connect_observer
            .as_deref()
            .unwrap_or(&engine_provider::IgnoreConnectSteps)
    }

    /// The port from [`addr`](Self::new), for the `port=` pair a SASL `OAUTHBEARER`
    /// response carries (RFC 7628 §3.1). `None` when the address has no parsable port,
    /// which drops the pair rather than inventing a number — it is optional for a
    /// bearer token. Splitting from the right leaves a bracketed IPv6 literal intact.
    pub(crate) fn port(&self) -> Option<u16> {
        port_of(&self.addr)
    }

    /// Where an IMAP sign-in goes, as the source is told: the TLS server name, the dial port
    /// (the default for the security when the address has none), and `imaps` or `imap`
    /// (`STARTTLS`) as the scheme, RFC 8314 §7's service names.
    pub(crate) fn origin(&self) -> Origin {
        let (scheme, default_port) = match self.security {
            ImapSecurity::ImplicitTls => ("imaps", 993),
            ImapSecurity::StartTls => ("imap", 143),
        };
        Origin::new(
            scheme,
            &self.server_name,
            self.port().unwrap_or(default_port),
        )
    }
}

impl core::fmt::Debug for ImapConfig {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ImapConfig")
            .field("addr", &self.addr)
            .field("server_name", &self.server_name)
            .field("credentials", &self.credentials)
            .field("security", &self.security)
            .field("managesieve", &self.managesieve)
            .field("since", &self.since)
            .finish_non_exhaustive()
    }
}

/// The port from a `host:port` dial address, or `None` when there is not a parsable
/// one. Shared by [`ImapConfig::port`] and the SMTP sender, which needs the same value
/// for its own `OAUTHBEARER` response.
pub(crate) fn port_of(addr: &str) -> Option<u16> {
    addr.rsplit_once(':')
        .and_then(|(_, port)| port.parse().ok())
}

#[cfg(test)]
mod tests {
    use engine_provider::{ConnectStep, IgnoreConnectSteps};

    use super::*;

    fn password() -> Credential {
        Credential::password("u", "p")
    }

    #[test]
    fn debug_shows_neither_the_secret_nor_the_username_whichever_credential_it_holds() {
        for credential in [
            Credential::password("alice", "hunter2"),
            Credential::bearer_for("alice@mail.test", "ya29.secret"),
        ] {
            let config = ImapConfig::new("mail.test:993", "mail.test", credential);
            let shown = format!("{config:?}");
            assert!(shown.contains("mail.test:993"), "{shown}");
            for leaked in ["hunter2", "ya29.secret", "alice"] {
                assert!(!shown.contains(leaked), "{leaked} leaked: {shown}");
            }
        }
    }

    #[test]
    fn the_origin_a_source_is_told_is_the_tls_name_the_port_and_how_tls_begins() {
        let implicit = ImapConfig::new("127.0.0.1:11993", "IMAP.Example.com", password());
        assert_eq!(
            implicit.origin(),
            Origin::new("imaps", "imap.example.com", 11993)
        );
        let starttls =
            ImapConfig::new("127.0.0.1:11143", "imap.example.com", password()).with_starttls();
        assert_eq!(
            starttls.origin(),
            Origin::new("imap", "imap.example.com", 11143)
        );
        // No port in the address: the default for how the session is secured.
        let bare = ImapConfig::new("imap.example.com", "imap.example.com", password());
        assert_eq!(bare.origin().port(), 993);
        assert_eq!(bare.with_starttls().origin().port(), 143);
    }

    #[test]
    fn the_dial_port_is_read_off_the_address_for_the_oauthbearer_response() {
        let port = |addr: &str| ImapConfig::new(addr, "h", password()).port();
        assert_eq!(port("imap.example.com:993"), Some(993));
        // A bracketed IPv6 literal keeps its colons; only the last one is the separator.
        assert_eq!(port("[::1]:11993"), Some(11993));
        // No port, or one that is not a number, drops the pair rather than inventing one.
        assert_eq!(port("imap.example.com"), None);
        assert_eq!(port("imap.example.com:imaps"), None);
        assert_eq!(port("imap.example.com:99999"), None);
    }

    #[test]
    fn the_builders_set_the_dial_settings_they_name() {
        let since = time::Date::from_calendar_date(2026, time::Month::March, 18).unwrap();
        let plain = ImapConfig::new("h:993", "h", password())
            .with_since(since)
            .with_smtp("h:25");
        assert_eq!(plain.since, Some(since));
        // IMAP defaults to implicit TLS until `with_starttls` flips it.
        assert_eq!(plain.security, ImapSecurity::ImplicitTls);
        let smtp = plain.smtp.expect("smtp configured");
        assert_eq!(smtp.addr, "h:25");
        // Plaintext MX path (no implicit TLS, no `AUTH PLAIN`).
        assert!(matches!(smtp.security, SmtpSecurity::Plaintext));

        let tls = ImapConfig::new("h:993", "h", password())
            .with_smtp_tls("h:465", "smtp.example.com")
            .smtp
            .expect("smtp configured");
        assert_eq!(tls.addr, "h:465");
        assert!(
            matches!(tls.security, SmtpSecurity::ImplicitTls { server_name } if server_name == "smtp.example.com")
        );

        let starttls = ImapConfig::new("h:143", "h", password())
            .with_starttls()
            .with_smtp_starttls("h:587", "smtp.example.com");
        assert_eq!(starttls.security, ImapSecurity::StartTls);
        let smtp = starttls.smtp.expect("smtp configured");
        assert_eq!(smtp.addr, "h:587");
        assert!(
            matches!(smtp.security, SmtpSecurity::StartTls { server_name } if server_name == "smtp.example.com")
        );
    }

    #[test]
    fn a_config_without_an_observer_reports_through_the_no_op_default() {
        let config = ImapConfig::new("h:993", "h", password());
        assert!(config.connect_observer.is_none());
        // Exercised rather than asserted on: the default's contract is that it does
        // nothing and does not panic.
        config.connect_observer().step(&ConnectStep::Authenticated);
        IgnoreConnectSteps.step(&ConnectStep::Authenticated);
    }

    #[test]
    fn the_configured_observer_is_the_one_the_dial_reports_through() {
        let seen = Arc::new(std::sync::Mutex::new(0_usize));
        let counter = Arc::clone(&seen);
        let config = ImapConfig::new("h:993", "h", password()).with_connect_observer(Arc::new(
            move |_: &ConnectStep<'_>| {
                *counter.lock().unwrap() += 1;
            },
        ));
        config.connect_observer().step(&ConnectStep::Authenticated);
        assert_eq!(*seen.lock().unwrap(), 1);
    }
}
