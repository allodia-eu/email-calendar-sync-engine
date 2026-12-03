//! What the endpoint adds to a pool's dials: the subject's latest source answers them, and two
//! subjects on one server never share a socket. The server is an in-process TLS fake that
//! records which user and password each connection signed in with and lists a folder named
//! after it.

use std::sync::Arc;

use engine_provider::{
    Credential, CredentialProtocol, CredentialRequest, CredentialSource, CredentialSubject,
    FixedCredential, Origin,
};

use super::LatestSource;

fn source(password: &str) -> Arc<dyn CredentialSource> {
    Arc::new(FixedCredential::new(
        CredentialSubject::new("a"),
        Credential::password("a@example.com", password),
    ))
}

async fn asked(latest: &LatestSource, request: &CredentialRequest<'_>) -> String {
    match latest.credential(request).await.expect("a credential") {
        Credential::Password { password, .. } => password.expose().to_owned(),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_dial_after_a_second_bind_presents_what_the_second_bind_answers() {
    let latest = LatestSource {
        subject: CredentialSubject::new("a"),
        current: std::sync::Mutex::new(source("first")),
    };
    let origin = Origin::new("imaps", "imap.example.com", 993);
    let request = CredentialRequest::new(CredentialProtocol::Imap, &origin);
    assert_eq!(asked(&latest, &request).await, "first");
    latest.set(source("second"));
    assert_eq!(asked(&latest, &request).await, "second");
    assert_eq!(latest.subject(), &CredentialSubject::new("a"));
}

use std::sync::Mutex;

use engine_core::ids::{AccountId, MailboxId};
use engine_provider::Provider;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{ServerConfig, pki_types::PrivatePkcs8KeyDer},
};

use crate::{ImapAccount, ImapEndpoint, ImapLimits, config::ImapConfig};

fn tls_pair() -> (TlsAcceptor, tokio_rustls::TlsConnector) {
    let generated =
        rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).expect("self-signed cert");
    let cert = generated.cert.der().clone();
    let key = PrivatePkcs8KeyDer::from(generated.key_pair.serialize_der());
    let config = ServerConfig::builder_with_provider(Arc::new(
        tokio_rustls::rustls::crypto::ring::default_provider(),
    ))
    .with_protocol_versions(tokio_rustls::rustls::DEFAULT_VERSIONS)
    .expect("protocol versions")
    .with_no_client_auth()
    .with_single_cert(vec![cert.clone()], key.into())
    .expect("server cert/key");
    let connector = engine_tls::client_config(&engine_tls::TlsPolicy::pinned(vec![cert]))
        .expect("client config")
        .connector();
    (TlsAcceptor::from(Arc::new(config)), connector)
}

/// Every `(user, password)` a connection signed in with, in order.
type Logins = Arc<Mutex<Vec<(String, String)>>>;

/// A server that takes any number of connections. Each lists one folder named after the user it
/// signed in as.
async fn serve(acceptor: TlsAcceptor) -> (u16, Logins) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let logins: Logins = Arc::default();
    let record = Arc::clone(&logins);
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let (acceptor, record) = (acceptor.clone(), Arc::clone(&record));
            tokio::spawn(async move {
                let Ok(tls) = acceptor.accept(tcp).await else {
                    return;
                };
                let mut buf = BufReader::new(tls);
                let _ = buf.write_all(b"* OK ready\r\n").await;
                let _ = buf.flush().await;
                let mut user = String::new();
                loop {
                    let mut line = String::new();
                    if buf.read_line(&mut line).await.unwrap_or(0) == 0 {
                        return;
                    }
                    let mut words = line.split_whitespace();
                    let tag = words.next().unwrap_or("*").to_owned();
                    let command = words.next().unwrap_or("").to_ascii_uppercase();
                    let reply = match command.as_str() {
                        "LOGIN" => {
                            let mut word =
                                || words.next().unwrap_or("").trim_matches('"').to_owned();
                            let (name, password) = (word(), word());
                            record.lock().unwrap().push((name.clone(), password));
                            user = name;
                            format!("{tag} OK LOGIN completed\r\n")
                        }
                        "CAPABILITY" => {
                            format!("* CAPABILITY IMAP4rev1 UIDPLUS\r\n{tag} OK done\r\n")
                        }
                        "LIST" => format!(
                            "* LIST (\\HasNoChildren) \"/\" \"folder-of-{user}\"\r\n{tag} OK done\r\n"
                        ),
                        "SELECT" | "EXAMINE" => format!(
                            "* 0 EXISTS\r\n* OK [UIDVALIDITY 1] v\r\n{tag} OK [READ-WRITE] done\r\n"
                        ),
                        "LOGOUT" => {
                            let _ = buf.write_all(format!("{tag} OK bye\r\n").as_bytes()).await;
                            return;
                        }
                        _ => format!("{tag} OK done\r\n"),
                    };
                    if buf.write_all(reply.as_bytes()).await.is_err() || buf.flush().await.is_err()
                    {
                        return;
                    }
                }
            });
        }
    });
    (port, logins)
}

fn config(port: u16, user: &str, password: &str) -> ImapConfig {
    let source: Arc<dyn CredentialSource> = Arc::new(FixedCredential::new(
        CredentialSubject::new(user),
        Credential::password(user, password),
    ));
    ImapConfig::from_credential_source(format!("127.0.0.1:{port}"), "127.0.0.1", source)
}

type Account = ImapAccount<tokio_rustls::client::TlsStream<tokio::net::TcpStream>>;

async fn folders(account: &Account) -> Vec<String> {
    let provider = account.provider(MailboxId::try_from("INBOX").unwrap());
    let id = AccountId::try_from("endpoint-test").unwrap();
    let sync = provider.sync_mailboxes(&id, None).await.expect("listing");
    sync.update
        .changed()
        .iter()
        .map(|f| format!("{:?}", f.name))
        .collect()
}

#[tokio::test]
async fn two_subjects_on_one_server_each_sign_in_as_themselves_and_list_their_own() {
    let (acceptor, connector) = tls_pair();
    let (port, logins) = serve(acceptor).await;
    let endpoint = ImapEndpoint::new(connector, ImapLimits::new());
    let a = endpoint
        .bind(config(port, "a@example.com", "pa"))
        .connect()
        .await
        .expect("a");
    let b = endpoint
        .bind(config(port, "b@example.com", "pb"))
        .connect()
        .await
        .expect("b");
    // Interleaved and at once, more than one connection each.
    let (fa, fb, ga, gb) = tokio::join!(folders(&a), folders(&b), folders(&a), folders(&b));
    assert!(
        fa[0].contains("folder-of-a@example.com") && ga == fa,
        "{fa:?}"
    );
    assert!(
        fb[0].contains("folder-of-b@example.com") && gb == fb,
        "{fb:?}"
    );
    let seen = logins.lock().unwrap().clone();
    assert!(
        seen.len() >= 3,
        "more than one connection each: {}",
        seen.len()
    );
    assert!(seen.iter().all(|(user, password)| {
        (user == "a@example.com" && password == "pa")
            || (user == "b@example.com" && password == "pb")
    }));
}

#[tokio::test]
async fn a_bind_after_forget_signs_in_afresh_as_its_own_subject() {
    let (acceptor, connector) = tls_pair();
    let (port, logins) = serve(acceptor).await;
    let endpoint = ImapEndpoint::new(connector, ImapLimits::new());
    let a = endpoint
        .bind(config(port, "a@example.com", "pa"))
        .connect()
        .await
        .expect("a");
    endpoint
        .bind(config(port, "b@example.com", "pb"))
        .connect()
        .await
        .expect("b");
    drop(a);
    endpoint.forget(&CredentialSubject::new("a@example.com"));
    let again = endpoint
        .bind(config(port, "a@example.com", "pa2"))
        .connect()
        .await
        .expect("a again");
    assert!(folders(&again).await[0].contains("folder-of-a@example.com"));
    assert!(
        logins
            .lock()
            .unwrap()
            .contains(&("a@example.com".to_owned(), "pa2".to_owned()))
    );
}

#[tokio::test]
async fn racing_first_binds_of_one_subject_keep_one_pool() {
    let (acceptor, connector) = tls_pair();
    let (port, _) = serve(acceptor).await;
    let endpoint = ImapEndpoint::new(connector, ImapLimits::new());
    let (x, y) = tokio::join!(
        endpoint.bind(config(port, "a@example.com", "pa")).connect(),
        endpoint.bind(config(port, "a@example.com", "pa")).connect(),
    );
    let (x, y) = (x.expect("x"), y.expect("y"));
    assert_eq!(endpoint.pools(), 1, "one subject, one pool, one budget");
    assert!(folders(&x).await[0].contains("folder-of-a"));
    assert!(folders(&y).await[0].contains("folder-of-a"));
}

#[tokio::test]
async fn a_pool_dials_with_the_source_of_the_latest_bind() {
    let (acceptor, connector) = tls_pair();
    let (port, logins) = serve(acceptor).await;
    let endpoint = ImapEndpoint::new(connector, ImapLimits::new());
    let first = endpoint
        .bind(config(port, "a@example.com", "old"))
        .connect()
        .await
        .expect("first");
    let second = endpoint
        .bind(config(port, "a@example.com", "new"))
        .connect()
        .await
        .expect("second");
    // Two workers at once: the second needs a dial beside the connection that rests.
    let provider = second.provider(MailboxId::try_from("INBOX").unwrap());
    let id = AccountId::try_from("endpoint-test").unwrap();
    let other = first.provider(MailboxId::try_from("INBOX").unwrap());
    let (x, y) = tokio::join!(
        provider.sync_mailboxes(&id, None),
        other.sync_mailboxes(&id, None)
    );
    x.expect("x");
    y.expect("y");
    let seen = logins.lock().unwrap().clone();
    assert_eq!(seen.first().map(|l| l.1.as_str()), Some("old"));
    assert!(
        seen.iter().skip(1).all(|(_, password)| password == "new"),
        "{seen:?}"
    );
    assert!(seen.len() >= 2, "a second connection was dialled: {seen:?}");
}

#[tokio::test]
async fn a_bind_whose_source_answers_for_another_account_is_refused() {
    let (acceptor, connector) = tls_pair();
    let (port, _) = serve(acceptor).await;
    let endpoint = ImapEndpoint::new(connector, ImapLimits::new());
    endpoint
        .bind(config(port, "a@example.com", "pa"))
        .connect()
        .await
        .expect("a");
    // Subject "a@example.com", but its credential names b.
    let wrong: Arc<dyn CredentialSource> = Arc::new(FixedCredential::new(
        CredentialSubject::new("a@example.com"),
        Credential::password("b@example.com", "pb"),
    ));
    let config =
        ImapConfig::from_credential_source(format!("127.0.0.1:{port}"), "127.0.0.1", wrong);
    let err = endpoint
        .bind(config)
        .connect()
        .await
        .map(|_| ())
        .expect_err("refused");
    assert_eq!(
        err.failure_class(),
        engine_core::error::FailureClass::InvalidState
    );
}

#[tokio::test]
async fn racing_first_binds_naming_different_accounts_let_exactly_one_through() {
    let (acceptor, connector) = tls_pair();
    let (port, _) = serve(acceptor).await;
    let endpoint = ImapEndpoint::new(connector, ImapLimits::new());
    let one_subject = |user: &str| {
        let source: Arc<dyn CredentialSource> = Arc::new(FixedCredential::new(
            CredentialSubject::new("one-subject"),
            Credential::password(user, "pw"),
        ));
        ImapConfig::from_credential_source(format!("127.0.0.1:{port}"), "127.0.0.1", source)
    };
    let (x, y) = tokio::join!(
        endpoint.bind(one_subject("a@example.com")).connect(),
        endpoint.bind(one_subject("b@example.com")).connect(),
    );
    assert_eq!(
        usize::from(x.is_ok()) + usize::from(y.is_ok()),
        1,
        "one account, one pool"
    );
    let refused = x.err().or(y.err()).expect("one was refused");
    assert_eq!(
        refused.failure_class(),
        engine_core::error::FailureClass::InvalidState
    );
}

#[tokio::test]
async fn a_credential_imap_cannot_present_fails_as_that_on_a_bind_that_finds_a_pool() {
    let (acceptor, connector) = tls_pair();
    let (port, _) = serve(acceptor).await;
    let endpoint = ImapEndpoint::new(connector, ImapLimits::new());
    endpoint
        .bind(config(port, "a@example.com", "pa"))
        .connect()
        .await
        .expect("a");
    // A bearer token without the account's username cannot be presented over IMAP.
    let source: Arc<dyn CredentialSource> = Arc::new(FixedCredential::new(
        CredentialSubject::new("a@example.com"),
        Credential::bearer("token"),
    ));
    let config =
        ImapConfig::from_credential_source(format!("127.0.0.1:{port}"), "127.0.0.1", source);
    let err = endpoint
        .bind(config)
        .connect()
        .await
        .map(|_| ())
        .expect_err("refused");
    assert_eq!(
        err.failure_class(),
        engine_core::error::FailureClass::Permanent
    );
}
