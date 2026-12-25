//! What the live suites that stand between a client and its server share: the TLS end of a proxy,
//! a client that sends plain commands, and a proxy that makes a server look like one with fewer
//! extensions, drops its connections on demand and keeps what the client sent.

#![allow(dead_code, unreachable_pub)]

use std::sync::{Arc, Mutex};

use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::watch,
};
use tokio_rustls::{
    TlsAcceptor,
    client::TlsStream,
    rustls::{
        ServerConfig,
        pki_types::{PrivatePkcs8KeyDer, ServerName},
    },
};

use super::imap_live::{Server, no_verify_connector};

/// The TLS end of a proxy, with a certificate of its own.
pub fn acceptor() -> TlsAcceptor {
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
    TlsAcceptor::from(Arc::new(config))
}

pub async fn dial(addr: &str) -> TlsStream<TcpStream> {
    let tcp = TcpStream::connect(addr).await.unwrap();
    let name = ServerName::try_from("localhost").unwrap();
    no_verify_connector().connect(name, tcp).await.unwrap()
}

/// Another client of the account, which sends what it is told and expects `OK`.
pub struct Raw {
    session: BufReader<TlsStream<TcpStream>>,
    sent: usize,
}

impl Raw {
    /// Signs in to `server`, reached at `addr`.
    pub async fn sign_in(server: &Server, addr: &str) -> Self {
        let mut session = BufReader::new(dial(addr).await);
        session.read_line(&mut String::new()).await.unwrap();
        let mut raw = Self { session, sent: 0 };
        let sign_in = format!("LOGIN \"{}\" \"{}\"", server.account, server.password);
        raw.ask(&sign_in).await.expect("the sign-in is accepted");
        raw
    }

    /// Sends `command`, and returns the untagged lines before its `OK`.
    pub async fn say(&mut self, command: &str) -> String {
        self.ask(command)
            .await
            .unwrap_or_else(|refused| panic!("{command}: {refused}"))
    }

    /// Sends `command`, and returns the untagged lines before its `OK`, or the refusal.
    pub async fn ask(&mut self, command: &str) -> Result<String, String> {
        self.sent += 1;
        let tag = format!("u{}", self.sent);
        let line = format!("{tag} {command}\r\n");
        self.session.write_all(line.as_bytes()).await.unwrap();
        self.session.flush().await.unwrap();
        let mut untagged = String::new();
        loop {
            let mut line = String::new();
            assert_ne!(
                self.session.read_line(&mut line).await.unwrap(),
                0,
                "closed"
            );
            if let Some(said) = line.strip_prefix(&format!("{tag} ")) {
                return if said.starts_with("OK") {
                    Ok(untagged)
                } else {
                    Err(said.to_owned())
                };
            }
            untagged.push_str(&line);
        }
    }
}

/// What a server is made to look like it lacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hides {
    /// Nothing: the server as it is.
    Nothing,
    /// `QRESYNC`.
    Qresync,
    /// `QRESYNC`, `CONDSTORE`, and the mod-sequence a `SELECT` states.
    ModSequences,
}

impl Hides {
    fn words(self) -> &'static [&'static str] {
        match self {
            Self::Nothing => &[],
            Self::Qresync => &["QRESYNC"],
            Self::ModSequences => &["QRESYNC", "CONDSTORE"],
        }
    }

    /// `line` as the client is to read it, or `None` where it is not to see it.
    fn through(self, line: Vec<u8>) -> Option<Vec<u8>> {
        let text = String::from_utf8_lossy(&line);
        if self == Self::ModSequences && text.starts_with("* OK [HIGHESTMODSEQ") {
            return None;
        }
        if self.words().is_empty() || !text.contains("CAPABILITY ") {
            return Some(line);
        }
        let mut text = text.into_owned();
        for word in self.words() {
            text = text.replace(&format!(" {word}"), "");
        }
        Some(text.into_bytes())
    }
}

/// A proxy in front of a server.
pub struct Proxy {
    pub addr: String,
    cut: watch::Sender<()>,
    sent: Arc<Mutex<Vec<String>>>,
}

impl Proxy {
    pub async fn before(upstream: String, hides: Hides) -> Self {
        let acceptor = acceptor();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let cut = watch::Sender::new(());
        let sent = Arc::new(Mutex::new(Vec::new()));
        let (cuts, commands) = (cut.clone(), Arc::clone(&sent));
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let server = dial(&upstream).await;
                let mut cut = cuts.subscribe();
                let (acceptor, commands) = (acceptor.clone(), Arc::clone(&commands));
                tokio::spawn(async move {
                    let client = acceptor.accept(tcp).await.unwrap();
                    tokio::select! {
                        () = pass_on(client, server, hides, &commands) => {}
                        _ = cut.changed() => {}
                    }
                });
            }
        });
        Self { addr, cut, sent }
    }

    /// Drops every connection open through it. A later one is taken as before.
    pub fn cut(&self) {
        self.cut.send_replace(());
    }

    /// The commands the client sent since this was last asked, without their tags.
    pub fn take_sent(&self) -> Vec<String> {
        core::mem::take(&mut self.sent.lock().unwrap())
    }
}

async fn pass_on(
    client: impl AsyncRead + AsyncWrite,
    server: impl AsyncRead + AsyncWrite,
    hides: Hides,
    commands: &Mutex<Vec<String>>,
) {
    let (mut from_client, mut to_client) = tokio::io::split(client);
    let (from_server, mut to_server) = tokio::io::split(server);
    let mut from_server = BufReader::new(from_server);
    let mut chunk = vec![0; 64 * 1024];
    let mut answer = Vec::new();
    loop {
        tokio::select! {
            read = from_client.read(&mut chunk) => {
                let Ok(read @ 1..) = read else { return };
                commands.lock().unwrap().extend(
                    String::from_utf8_lossy(&chunk[..read])
                        .lines()
                        .filter_map(|line| line.split_once(' '))
                        .map(|(_, command)| command.to_owned()),
                );
                if to_server.write_all(&chunk[..read]).await.is_err()
                    || to_server.flush().await.is_err()
                {
                    return;
                }
            }
            // `read_until` keeps a partial line in `answer` when the other side wins the race.
            read = from_server.read_until(b'\n', &mut answer) => {
                let Ok(1..) = read else { return };
                let Some(line) = hides.through(core::mem::take(&mut answer)) else { continue };
                if to_client.write_all(&line).await.is_err() || to_client.flush().await.is_err() {
                    return;
                }
            }
        }
    }
}
