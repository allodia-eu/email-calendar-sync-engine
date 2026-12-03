//! Gated live: one `ImapEndpoint` serves several users of one server. Each sees only its own
//! mailbox while all are used interleaved and at once, a pool reused after its account was
//! dropped keeps its subject and logs in no more, and a ceiling of two sockets makes a third
//! subject's dial wait for a watch to end and take a resting connection when there is one.
//!
//! The offline suites assert the registry and the dial; only a server says that the socket a
//! pool reuses is still its user's. Each claim has its control: the users' folder listings
//! differ (the test makes a folder of its own in the first user's account and removes it on
//! every path, so a fresh seed differs too), so a pool handed to the wrong subject lists the
//! wrong set; logins are counted through the connect observer, which counts a dial once;
//! and the waiting dial is shown pending before the watch ends.
//!
//! Stalwart: alice, bob, carol. Dovecot rev1 and rev2: alice, bob, support (its static passdb
//! knows every name). Skips with no address.
//!
//! ```sh
//! STALWART_HTTP_ADDR=127.0.0.1:18080 DOVECOT_REV1_IMAP_ADDR=127.0.0.1:11994 \
//!   DOVECOT_REV2_IMAP_ADDR=127.0.0.1:11995 \
//!   cargo test -p provider-imap --test live_imap_endpoint -- --nocapture
//! ```

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use engine_core::{
    error::FailureClass,
    ids::{AccountId, MailboxId},
};
use engine_provider::{
    ConnectObserver, ConnectStep, Credential, CredentialSource, CredentialSubject, FixedCredential,
    MailboxEdit, MailboxWrites, Provider,
};
use provider_imap::{DEFAULT_IDLE_KEEPALIVE, ImapConfig, ImapEndpoint, ImapLimits};

/// Counts successful logins, one per socket opened.
#[derive(Default)]
struct Logins(AtomicUsize);

impl ConnectObserver for Logins {
    fn step(&self, step: &ConnectStep<'_>) {
        if matches!(step, ConnectStep::Authenticated) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
}

#[derive(Clone)]
struct Server {
    label: &'static str,
    addr: String,
    users: [(&'static str, &'static str); 3],
}

fn servers() -> Vec<Server> {
    let mut found = Vec::new();
    if std::env::var("STALWART_HTTP_ADDR").is_ok_and(|v| !v.is_empty()) {
        found.push(Server {
            label: "stalwart",
            addr: std::env::var("STALWART_IMAP_ADDR").unwrap_or_else(|_| "127.0.0.1:11993".into()),
            users: [
                ("alice@test.local", "harness-alice-pw"),
                ("bob@test.local", "harness-bob-pw"),
                ("carol@test.local", "harness-carol-pw"),
            ],
        });
    }
    for (label, var) in [
        ("dovecot-rev1", "DOVECOT_REV1_IMAP_ADDR"),
        ("dovecot-rev2", "DOVECOT_REV2_IMAP_ADDR"),
    ] {
        if let Ok(addr) = std::env::var(var).filter_empty() {
            found.push(Server {
                label,
                addr,
                users: [
                    ("alice@test.local", "dovecot-alice-pw"),
                    ("bob@test.local", "dovecot-alice-pw"),
                    ("support@test.local", "dovecot-alice-pw"),
                ],
            });
        }
    }
    found
}

trait FilterEmpty {
    fn filter_empty(self) -> Self;
}

impl FilterEmpty for Result<String, std::env::VarError> {
    fn filter_empty(self) -> Self {
        self.and_then(|v| {
            if v.is_empty() {
                Err(std::env::VarError::NotPresent)
            } else {
                Ok(v)
            }
        })
    }
}

fn endpoint(limits: ImapLimits) -> ImapEndpoint {
    ImapEndpoint::new(
        engine_tls::TlsClientConfig::dangerous_accept_any().connector(),
        limits,
    )
}

fn config(server: &Server, user: usize, logins: &Arc<Logins>) -> ImapConfig {
    let (name, password) = server.users[user];
    let host = server
        .addr
        .rsplit_once(':')
        .map_or("localhost", |(host, _)| host);
    let source: Arc<dyn CredentialSource> = Arc::new(FixedCredential::new(
        CredentialSubject::new(format!("live-imap-endpoint-{name}")),
        Credential::password(name, password),
    ));
    ImapConfig::from_credential_source(server.addr.as_str(), host, source)
        .with_connect_observer(Arc::clone(logins) as Arc<dyn ConnectObserver>)
}

type Account = provider_imap::ImapAccount<tokio_rustls::client::TlsStream<tokio::net::TcpStream>>;

async fn connect(
    endpoint: &ImapEndpoint,
    server: &Server,
    user: usize,
    logins: &Arc<Logins>,
) -> Account {
    endpoint
        .bind(config(server, user, logins))
        .connect()
        .await
        .unwrap_or_else(|err| panic!("{} user {user}: {:?}", server.label, err.failure_class()))
}

/// Makes a folder of its own in user 0's account, so that account differs from every other
/// whatever earlier runs left behind, and returns its id.
async fn make_marker(endpoint: &ImapEndpoint, server: &Server, logins: &Arc<Logins>) -> MailboxId {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let account = connect(endpoint, server, 0, logins).await;
    let id = AccountId::try_from("live-imap-endpoint").unwrap();
    let receipt = account
        .provider(MailboxId::try_from("INBOX").unwrap())
        .edit_mailbox(
            &id,
            &MailboxEdit::create(format!("EndpointMarker{nanos}"), None),
        )
        .await
        .unwrap_or_else(|err| panic!("marker create failed as {:?}", err.class()));
    receipt.mailbox.expect("the create names the folder")
}

async fn remove_marker(endpoint: &ImapEndpoint, server: &Server, marker: MailboxId) {
    let account = connect(endpoint, server, 0, &Arc::new(Logins::default())).await;
    let id = AccountId::try_from("live-imap-endpoint").unwrap();
    account
        .provider(MailboxId::try_from("INBOX").unwrap())
        .edit_mailbox(&id, &MailboxEdit::Delete { target: marker })
        .await
        .unwrap_or_else(|err| panic!("marker delete failed as {:?}", err.class()));
}

/// The folder set the account lists, sorted. A failure panics with its class alone.
async fn folders(account: &Account) -> Vec<String> {
    let provider = account.provider(MailboxId::try_from("INBOX").unwrap());
    let id = AccountId::try_from("live-imap-endpoint").unwrap();
    let sync = provider
        .sync_mailboxes(&id, None)
        .await
        .unwrap_or_else(|err| panic!("listing failed as {:?}", err.class()));
    let mut names: Vec<String> = sync
        .update
        .changed()
        .iter()
        .map(|folder| format!("{:?}", folder.name))
        .collect();
    names.sort();
    names
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_users_of_one_endpoint_see_only_their_own_mailbox_and_a_reused_pool_keeps_its_subject()
{
    let all = servers();
    if all.is_empty() {
        eprintln!("skipping live_imap_endpoint: no IMAP harness address set");
        return;
    }
    for server in &all {
        // The marker lives in user 0's account for the whole check and goes on every path:
        // the check runs as its own task, so a failed assert is a join error, read after
        // the removal.
        let outer = endpoint(ImapLimits::new());
        let marker = make_marker(&outer, server, &Arc::new(Logins::default())).await;
        let checked = tokio::spawn(users_see_only_their_own(server.clone())).await;
        remove_marker(&outer, server, marker).await;
        if let Err(err) = checked {
            std::panic::resume_unwind(err.into_panic());
        }
    }
}

async fn users_see_only_their_own(server: Server) {
    let server = &server;
    let logins = Arc::new(Logins::default());
    let endpoint = endpoint(ImapLimits::new());
    let (a, b, c) = (
        connect(&endpoint, server, 0, &logins).await,
        connect(&endpoint, server, 1, &logins).await,
        connect(&endpoint, server, 2, &logins).await,
    );
    let (own_a, own_b, own_c) = tokio::join!(folders(&a), folders(&b), folders(&c));
    assert!(
        own_a != own_b,
        "{}: the control, two mailboxes differ",
        server.label
    );
    // Interleaved and at once, round after round.
    for round in 0..4 {
        let (fx, fy, fz) = tokio::join!(folders(&a), folders(&b), folders(&c));
        assert!(
            fx == own_a && fy == own_b && fz == own_c,
            "{} round {round}: a user's listing changed",
            server.label
        );
    }
    // Returned and bound again: the subject's pool answers, and no new login happened.
    let before = logins.0.load(Ordering::SeqCst);
    drop(a);
    let again = connect(&endpoint, server, 0, &logins).await;
    assert!(
        folders(&again).await == own_a,
        "{}: the pool did not keep its subject",
        server.label
    );
    assert_eq!(
        logins.0.load(Ordering::SeqCst),
        before,
        "{}: reuse logs in no more",
        server.label
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_a_ceiling_of_two_sockets_makes_a_third_subject_wait_then_succeed() {
    let all = servers();
    if all.is_empty() {
        eprintln!("skipping live_imap_endpoint: no IMAP harness address set");
        return;
    }
    let inbox = MailboxId::try_from("INBOX").unwrap();
    for server in &all {
        let logins = Arc::new(Logins::default());
        let endpoint = endpoint(ImapLimits::new().with_process_max(2));
        let a = connect(&endpoint, server, 0, &logins).await;
        let b = connect(&endpoint, server, 1, &logins).await;

        // A third subject with both sockets resting: one is closed for it at once.
        let c = tokio::time::timeout(
            Duration::from_secs(20),
            connect(&endpoint, server, 2, &logins),
        )
        .await
        .unwrap_or_else(|_| panic!("{}: a resting socket was not freed", server.label));
        let _ = folders(&c).await;
        // The shed subjects dial again for themselves, within the ceiling.
        drop(c);
        let _ = folders(&a).await;
        let _ = folders(&b).await;

        // Both held by watches, which are never closed for another subject.
        let watch_a = a.watch(inbox.clone(), DEFAULT_IDLE_KEEPALIVE).await;
        let watch_b = b.watch(inbox.clone(), DEFAULT_IDLE_KEEPALIVE).await;
        let (Ok(watch_a), Ok(watch_b)) = (watch_a, watch_b) else {
            eprintln!(
                "{}: no IDLE or no headroom, the watch half is skipped",
                server.label
            );
            continue;
        };
        // C's pool is forgotten, so its next bind has to dial: a bind that finds a pool dials
        // nothing.
        endpoint.forget(&CredentialSubject::new(format!(
            "live-imap-endpoint-{}",
            server.users[2].0
        )));
        let waiting = {
            let (endpoint, logins) = (endpoint.clone(), Arc::clone(&logins));
            let (addr, users) = (server.addr.clone(), server.users);
            let label = server.label;
            tokio::spawn(async move {
                let server = Server { label, addr, users };
                connect(&endpoint, &server, 2, &logins).await
            })
        };
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(
            !waiting.is_finished(),
            "{}: the dial waits while both sockets are watching",
            server.label
        );
        drop(watch_b);
        let _third = tokio::time::timeout(Duration::from_secs(20), waiting)
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "{}: the dial did not succeed after a watch ended",
                    server.label
                )
            })
            .expect("task");
        drop(watch_a);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_a_ceiling_held_by_watches_fails_retryable_when_nothing_frees() {
    let all = servers();
    let Some(server) = all.first() else {
        eprintln!("skipping live_imap_endpoint: no IMAP harness address set");
        return;
    };
    let inbox = MailboxId::try_from("INBOX").unwrap();
    let logins = Arc::new(Logins::default());
    let endpoint = endpoint(ImapLimits::new().with_process_max(2));
    let a = connect(&endpoint, server, 0, &logins).await;
    let b = connect(&endpoint, server, 1, &logins).await;
    let (Ok(_watch_a), Ok(_watch_b)) = (
        a.watch(inbox.clone(), DEFAULT_IDLE_KEEPALIVE).await,
        b.watch(inbox, DEFAULT_IDLE_KEEPALIVE).await,
    ) else {
        eprintln!("{}: no IDLE, skipped", server.label);
        return;
    };
    let err = endpoint
        .bind(config(server, 2, &logins))
        .connect()
        .await
        .map(|_| ())
        .expect_err("both sockets are watching");
    assert_eq!(err.failure_class(), FailureClass::Retryable);
}
