//! Gated live integration: changes to one message that waited together, drained into a real IMAP
//! server (`provider-jmap/tests/waiting_writes/mod.rs`, the cases JMAP runs too), and changes to a
//! message another client moved meanwhile, which a server answers `OK` without doing anything.
//!
//! One test per server, on every server configured (`common/imap_live.rs`).

#![cfg(feature = "import")]

use core::future::ready;

use engine_core::{error::FailureClass, ids::MailboxId};
use engine_sync::DrainOutcome;
use provider_imap::ImapAccount;
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;

#[path = "common/imap_live.rs"]
mod imap_live;
#[path = "../../provider-jmap/tests/waiting_writes/mod.rs"]
mod waiting_writes;

use imap_live::{DOVECOT_REV1, DOVECOT_REV2, LiveProvider, STALWART, Server, connect_account};
use waiting_writes::{Change, Scene, Site, check};

struct Imap(ImapAccount<TlsStream<TcpStream>>);

impl Site for Imap {
    type Provider = LiveProvider;

    fn bound(&self, mailbox: &MailboxId) -> impl Future<Output = LiveProvider> {
        ready(self.0.provider(mailbox.clone()))
    }
}

/// Every change to a message that has left its folder is a conflict, and touches nothing.
async fn check_what_has_left(site: &Imap) {
    let mut wrong = Vec::new();
    for change in [
        Change::Read,
        Change::Unread,
        Change::Move(2),
        Change::Junk(2),
        Change::Delete,
    ] {
        let scene = Scene::new(site).await;
        let (key, ..) = scene.copy(0).await.expect("the imported message");
        scene.elsewhere(&key, 1).await;
        let report = scene.drain(&key, &[change]).await;
        let found = scene.found().await;
        scene.clear().await;
        let conflict = DrainOutcome::Failed {
            class: FailureClass::Conflict,
        };
        eprintln!("{change:?} once it has left: {:?}", report.attempted);
        if report.attempted[0].outcome != conflict || found != [(1, false, false)] {
            wrong.push(format!("{change:?}: {found:?}, {report:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

async fn waited_on(server: Server) {
    if let Some(account) = connect_account(&server, "waiting IMAP writes").await {
        check(&Imap(account)).await;
    }
}

async fn left_on(server: Server) {
    if let Some(account) = connect_account(&server, "writes to a message that has left").await {
        check_what_has_left(&Imap(account)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stalwart_leaves_the_message_where_it_was_last_put() {
    waited_on(STALWART).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dovecot_rev1_leaves_the_message_where_it_was_last_put() {
    waited_on(DOVECOT_REV1).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dovecot_rev2_leaves_the_message_where_it_was_last_put() {
    waited_on(DOVECOT_REV2).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_to_what_has_left_a_stalwart_folder_is_a_conflict() {
    left_on(STALWART).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_to_what_has_left_a_dovecot_rev1_folder_is_a_conflict() {
    left_on(DOVECOT_REV1).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_to_what_has_left_a_dovecot_rev2_folder_is_a_conflict() {
    left_on(DOVECOT_REV2).await;
}
