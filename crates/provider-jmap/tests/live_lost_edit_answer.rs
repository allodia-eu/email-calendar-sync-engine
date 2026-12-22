//! Gated live integration: a mail write that Stalwart made over JMAP, whose answer the client
//! never got or got as a server error (`lost_answer/edits.rs`).
//!
//! One test per fault. The scratch account `bob@` holds what a case makes, in folders of its own
//! that the case removes.
//!
//! ```sh
//! STALWART_HTTP_ADDR=127.0.0.1:18080 \
//!   cargo test -p provider-jmap --all-features --test live_lost_edit_answer -- --nocapture
//! ```

#![cfg(feature = "import")]

use std::sync::{Arc, atomic::AtomicUsize};

use engine_core::{ids::MailboxId, mail::MailboxRole, sync::SyncUpdate};
use engine_provider::Provider;
use provider_jmap::JmapProvider;
use stalwart_harness::Harness;

#[path = "lost_answer/edits.rs"]
mod edits;
#[allow(
    dead_code,
    reason = "shared with the send suite, which also holds an answer back"
)]
mod lost_answer;

use edits::{Site, Verb, check};
use lost_answer::{Instead, account, connect, harness, proxy};

struct Jmap {
    harness: Harness,
    instead: Instead,
}

impl Site for Jmap {
    type Provider = JmapProvider;

    async fn direct(&self, _mailbox: &MailboxId) -> JmapProvider {
        let base = format!("http://{}", self.harness.http_addr);
        connect(&base, self.harness.scratch[0].auth()).await
    }

    async fn deletes_from(&self, folder: &MailboxId) -> MailboxId {
        let direct = self.direct(folder).await;
        let folders = direct.sync_mailboxes(&account(), None).await.unwrap();
        let SyncUpdate::Snapshot { objects, .. } = folders.update else {
            panic!("a cursorless folder sync is a snapshot");
        };
        let trash = objects
            .into_iter()
            .find(|mailbox| mailbox.role == Some(MailboxRole::Trash));
        trash.expect("a Trash").id
    }

    async fn losing(&self, verb: Verb) -> (JmapProvider, Arc<AtomicUsize>) {
        let method = match verb {
            Verb::FolderCreate | Verb::FolderRename | Verb::FolderDelete => "Mailbox/set",
            _ => "Email/set",
        };
        let (base, requests) = proxy(self.harness.http_addr.clone(), method, self.instead).await;
        let provider = connect(&base, self.harness.scratch[0].auth()).await;
        (provider, requests)
    }
}

async fn loses(instead: Instead) {
    if let Some(harness) = harness() {
        check(&Jmap { harness, instead }).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_edits_whose_answer_was_dropped() {
    loses(Instead::Nothing).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_edits_whose_answer_was_cut_short() {
    loses(Instead::HalfOfIt).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_edits_whose_answer_became_a_500() {
    loses(Instead::Error("500 Internal Server Error")).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_edits_whose_answer_became_a_503() {
    loses(Instead::Error("503 Service Unavailable")).await;
}
