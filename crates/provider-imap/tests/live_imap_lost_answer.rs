//! Gated live integration: a mail write that a real IMAP server made, whose answer the client
//! never got (`provider-jmap/tests/lost_answer/edits.rs`, the cases JMAP runs too).
//!
//! The client signs in through a proxy that ends its TLS, passes everything on, and loses the
//! completion of one command of the verb under test once the server has sent it: the first, and in
//! a case of its own a later one of each verb that takes several. Another
//! client then works on the account past the proxy, undeleting a message included.
//!
//! One test per server and fault, on every server configured (`common/imap_live.rs`).

#![cfg(feature = "import")]

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use engine_core::ids::{MailboxId, ProviderKey};
use provider_imap::ImapAccount;
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};
use tokio_rustls::{
    TlsAcceptor,
    client::TlsStream,
    rustls::{
        ServerConfig,
        pki_types::{PrivatePkcs8KeyDer, ServerName},
    },
};

#[path = "../../provider-jmap/tests/lost_answer/edits.rs"]
mod edits;
#[path = "common/imap_live.rs"]
mod imap_live;

use edits::{Site, VERBS, Verb, check};
use imap_live::{
    DOVECOT_REV1, DOVECOT_REV2, LiveProvider, STALWART, Server, connect_account,
    connect_account_at, no_verify_connector,
};

/// What the client gets in place of the completion, `TAG` standing for the command's tag; the
/// connection then closes.
type Instead = &'static str;

const NOTHING: Instead = "";
const HALF_OF_IT: Instead = "TAG O";
const GOODBYE: Instead = "* BYE going away\r\n";

/// The cases that lose the answer to a later command.
const LATER: [Verb; 6] = [
    Verb::FlagAndUnflag,
    Verb::DeleteRemoval,
    Verb::ReportMove,
    Verb::DraftSaveAgain,
    Verb::FolderTreeDelete,
    Verb::LabelDeleteSecond,
];

struct Imap {
    server: Server,
    addr: String,
    account: ImapAccount<TlsStream<TcpStream>>,
    instead: Instead,
}

impl Site for Imap {
    type Provider = LiveProvider;

    const UNDELETES: bool = true;

    fn direct(&self, mailbox: &MailboxId) -> impl Future<Output = LiveProvider> {
        core::future::ready(self.account.provider(mailbox.clone()))
    }

    fn verbs(&self) -> impl Iterator<Item = Verb> {
        VERBS.into_iter().chain(LATER)
    }

    async fn losing(&self, verb: Verb) -> (LiveProvider, Arc<AtomicUsize>) {
        let (command, nth) = match verb {
            Verb::Flag | Verb::Delete | Verb::Report | Verb::LabelDelete => ("UID STORE", 1),
            Verb::FlagAndUnflag | Verb::LabelDeleteSecond => ("UID STORE", 2),
            Verb::Move | Verb::ReportMove => ("UID MOVE", 1),
            Verb::DeleteRemoval | Verb::DraftSaveAgain => ("UID EXPUNGE", 1),
            Verb::DraftSave => ("APPEND", 1),
            Verb::FolderCreate => ("CREATE", 1),
            Verb::FolderRename => ("RENAME", 1),
            Verb::FolderDelete => ("DELETE", 1),
            Verb::FolderTreeDelete => ("DELETE", 2),
        };
        let lost = Lost {
            command,
            nth,
            instead: self.instead,
        };
        let (addr, commands) = proxy(self.addr.clone(), lost).await;
        let account = connect_account_at(&self.server, &addr).await;
        let inbox = MailboxId::try_from("INBOX").unwrap();
        (account.provider(inbox), commands)
    }

    /// Takes `\Deleted` off the message, which no neutral edit does.
    async fn undelete(&self, key: &ProviderKey) {
        let (place, folder) = key.as_str().split_once('@').expect("an IMAP message key");
        let (_, uid) = place.rsplit_once(":u").expect("an IMAP message key");
        let mut session = BufReader::new(dial(&self.addr).await);
        let mut greeting = String::new();
        session.read_line(&mut greeting).await.unwrap();
        let sign_in = format!(
            "LOGIN \"{}\" \"{}\"",
            self.server.account, self.server.password
        );
        say(&mut session, "u1", &sign_in).await;
        say(&mut session, "u2", &format!("SELECT \"{folder}\"")).await;
        let marked = say(&mut session, "u3", &format!("UID FETCH {uid} (FLAGS)")).await;
        assert!(
            marked.contains("\\Deleted"),
            "the server marked it: {marked}"
        );
        let unmark = format!("UID STORE {uid} -FLAGS.SILENT (\\Deleted)");
        say(&mut session, "u4", &unmark).await;
    }
}

/// Sends `command`, and returns the untagged lines before its `OK`.
async fn say<S>(session: &mut BufReader<S>, tag: &str, command: &str) -> String
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let line = format!("{tag} {command}\r\n");
    session.write_all(line.as_bytes()).await.unwrap();
    session.flush().await.unwrap();
    let mut untagged = String::new();
    loop {
        let mut line = String::new();
        assert_ne!(session.read_line(&mut line).await.unwrap(), 0, "closed");
        if let Some(said) = line.strip_prefix(&format!("{tag} ")) {
            assert!(said.starts_with("OK"), "{tag}: {said}");
            return untagged;
        }
        untagged.push_str(&line);
    }
}

async fn dial(addr: &str) -> TlsStream<TcpStream> {
    let tcp = TcpStream::connect(addr).await.unwrap();
    let name = ServerName::try_from("localhost").unwrap();
    no_verify_connector().connect(name, tcp).await.unwrap()
}

/// The completion that is lost: of the `nth` command opening with `command`.
#[derive(Clone, Copy)]
struct Lost {
    command: &'static str,
    nth: usize,
    instead: Instead,
}

/// A proxy to `upstream` that loses `lost` once the server has sent it. Its address, and how many
/// such commands it passed on, that one included and the ones before it not.
async fn proxy(upstream: String, lost: Lost) -> (String, Arc<AtomicUsize>) {
    let generated = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
    let key = PrivatePkcs8KeyDer::from(generated.key_pair.serialize_der());
    let config = ServerConfig::builder_with_provider(Arc::new(
        tokio_rustls::rustls::crypto::ring::default_provider(),
    ))
    .with_protocol_versions(tokio_rustls::rustls::DEFAULT_VERSIONS)
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(vec![generated.cert.der().clone()], key.into())
    .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let seen = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&seen);
    let earlier = Arc::new(AtomicUsize::new(lost.nth - 1));
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let (acceptor, count) = (acceptor.clone(), Arc::clone(&count));
            let earlier = Arc::clone(&earlier);
            let server = dial(&upstream).await;
            tokio::spawn(async move {
                let client = acceptor.accept(tcp).await.unwrap();
                session(client, server, lost, &earlier, &count).await;
            });
        }
    });
    (addr, seen)
}

/// One session, until either side ends it or the answer is lost.
async fn session(
    client: impl AsyncRead + AsyncWrite,
    server: impl AsyncRead + AsyncWrite,
    lost: Lost,
    earlier: &AtomicUsize,
    count: &AtomicUsize,
) {
    let (from_client, mut to_client) = tokio::io::split(client);
    let (from_server, mut to_server) = tokio::io::split(server);
    let (mut from_client, mut from_server) =
        (BufReader::new(from_client), BufReader::new(from_server));
    // The tag whose completion is lost.
    let mut losing: Option<String> = None;
    let mut chunk = vec![0; 64 * 1024];
    let mut answer = Vec::new();
    loop {
        tokio::select! {
            read = from_client.read(&mut chunk) => {
                let Ok(read @ 1..) = read else { return };
                for line in String::from_utf8_lossy(&chunk[..read]).lines() {
                    let Some((tag, rest)) = line.split_once(' ') else { continue };
                    if !rest.starts_with(lost.command) {
                        continue;
                    }
                    let left = |left: usize| left.checked_sub(1);
                    if earlier.try_update(Ordering::SeqCst, Ordering::SeqCst, left).is_ok() {
                        continue;
                    }
                    if count.fetch_add(1, Ordering::SeqCst) == 0 {
                        losing = Some(tag.to_owned());
                    }
                }
                if to_server.write_all(&chunk[..read]).await.is_err()
                    || to_server.flush().await.is_err()
                {
                    return;
                }
            }
            // `read_until` keeps a partial line in `answer` when the other side wins the race.
            read = from_server.read_until(b'\n', &mut answer) => {
                let Ok(1..) = read else { return };
                let line = std::mem::take(&mut answer);
                let completes = losing
                    .as_ref()
                    .is_some_and(|tag| line.starts_with(format!("{tag} ").as_bytes()));
                if completes {
                    let said = String::from_utf8_lossy(&line);
                    assert!(said.contains(" OK"), "the server carried it out: {said}");
                    let said = lost.instead.replace("TAG", losing.as_deref().unwrap_or_default());
                    let _ = to_client.write_all(said.as_bytes()).await;
                    let _ = to_client.shutdown().await;
                    return;
                }
                if to_client.write_all(&line).await.is_err() || to_client.flush().await.is_err() {
                    return;
                }
            }
        }
    }
}

async fn loses(server: Server, instead: Instead) {
    let Some(account) = connect_account(&server, "a lost IMAP answer").await else {
        return;
    };
    let addr = std::env::var(server.addr_var).unwrap();
    check(&Imap {
        server,
        addr,
        account,
        instead,
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stalwart_drops_the_answer() {
    loses(STALWART, NOTHING).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stalwart_cuts_the_answer_short() {
    loses(STALWART, HALF_OF_IT).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stalwart_says_goodbye_instead() {
    loses(STALWART, GOODBYE).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dovecot_rev1_drops_the_answer() {
    loses(DOVECOT_REV1, NOTHING).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dovecot_rev1_cuts_the_answer_short() {
    loses(DOVECOT_REV1, HALF_OF_IT).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dovecot_rev1_says_goodbye_instead() {
    loses(DOVECOT_REV1, GOODBYE).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dovecot_rev2_drops_the_answer() {
    loses(DOVECOT_REV2, NOTHING).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dovecot_rev2_cuts_the_answer_short() {
    loses(DOVECOT_REV2, HALF_OF_IT).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dovecot_rev2_says_goodbye_instead() {
    loses(DOVECOT_REV2, GOODBYE).await;
}
