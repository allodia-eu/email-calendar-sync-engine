//! What the tests that record a store file share: the engine they may run, the server they may
//! record, and a connection they can cut.

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    process::Command,
};

use stalwart_harness::Harness;
use tokio::{
    net::{TcpListener, TcpStream},
    task::{JoinHandle, JoinSet},
};

/// The account the harness seeds, the only one that may be recorded.
const SEEDED: &str = "alice@test.local";

/// A TCP forwarder in front of the server, so the connection of a working provider can be cut.
pub(crate) struct Link {
    pub(crate) addr: SocketAddr,
    forwarding: JoinHandle<()>,
}

impl Link {
    pub(crate) async fn to(target: String) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("address");
        let forwarding = tokio::spawn(async move {
            // Owned by this task, so aborting it closes every connection with the listener.
            let mut open = JoinSet::new();
            while let Ok((mut client, _)) = listener.accept().await {
                let target = target.clone();
                open.spawn(async move {
                    if let Ok(mut server) = TcpStream::connect(target).await {
                        let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
                    }
                });
            }
        });
        Self { addr, forwarding }
    }

    /// Cuts the connection: what is open closes, and a new one is refused.
    pub(crate) async fn cut(self) {
        self.forwarding.abort();
        let _ = self.forwarding.await;
        assert!(
            TcpStream::connect(self.addr).await.is_err(),
            "the link still accepts connections"
        );
    }
}

/// Runs git in this checkout and returns what it printed.
fn git(arguments: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(root())
        .args(arguments)
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git {arguments:?}: {out:?}");
    String::from_utf8(out.stdout)
        .expect("UTF-8")
        .trim()
        .to_owned()
}

pub(crate) fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The commit of `main` whose engine is running: this checkout may add tests to it, and no more.
/// What decides the engine is its sources, its manifests, the lock file and the toolchain, whether
/// a difference is committed, only in the working tree, or in a file git does not track.
pub(crate) fn engine_revision() -> String {
    const ENGINE: [&str; 5] = [
        "crates/*/src/**",
        "Cargo.toml",
        "Cargo.lock",
        "crates/*/Cargo.toml",
        "rust-toolchain.toml",
    ];
    let base = git(&["merge-base", "HEAD", "origin/main"]);
    let changed = [&["diff", "--name-only", base.as_str(), "--"], &ENGINE[..]].concat();
    assert_eq!(git(&changed), "", "the engine is not the one at {base}");
    let untracked = [&["ls-files", "--others", "--"], &ENGINE[..]].concat();
    assert_eq!(git(&untracked), "", "untracked files in the engine");
    base
}

/// Refuses any server but one on this machine and any account but the seeded one: what the
/// recorder syncs is committed to a public repository.
pub(crate) fn refuse_a_real_mailbox(harness: &Harness) {
    let addr: SocketAddr = harness
        .http_addr
        .parse()
        .expect("STALWART_HTTP_ADDR is an IP address and a port");
    assert!(addr.ip().is_loopback(), "{addr} is not this machine");
    assert_eq!(harness.account, SEEDED, "not the seeded account");
}

/// The pinned image the harness runs.
pub(crate) fn server_image() -> String {
    std::fs::read_to_string(root().join("docker/stalwart/docker-compose.yml"))
        .expect("compose file")
        .lines()
        .find_map(|line| line.trim().strip_prefix("image: ").map(str::to_owned))
        .expect("an image")
}
