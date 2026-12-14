//! Gated live integration: whether Stalwart keeps an Email's id after a later import merges two
//! threads (STALWART-17), against the Stalwart harness.
//!
//! Three messages of one reply chain, `oldest` (no reply headers), `middle` (replies to the
//! oldest) and `newest` (replies to the middle, and names no other). Imported newest, oldest,
//! middle, the third import joins two threads that held one message each. Imported oldest first,
//! every import joins the thread of the one before. Each id the import answered is compared with
//! the id the account lists afterwards.
//!
//! It runs as the scratch account `carol@` and deletes its folders whether it passes or not.
//!
//! ```sh
//! STALWART_HTTP_ADDR=127.0.0.1:18080 \
//!   cargo test -p provider-jmap --all-features --test live_email_id_stability -- --nocapture
//! ```

#![cfg(feature = "import")]

use std::{
    collections::BTreeMap,
    panic::{AssertUnwindSafe, resume_unwind},
    time::{SystemTime, UNIX_EPOCH},
};

use engine_core::{
    ids::{AccountId, MailboxId, ProviderKey},
    mail::Message,
    membership::Memberships,
    raw::RawMime,
    sync::SyncUpdate,
};
use engine_provider::{MailboxEdit, MailboxWrites, Provider, import::MessageImport};
use futures_util::FutureExt;
use provider_jmap::{Credentials, JmapConfig, JmapProvider};
use stalwart_harness::Harness;

fn account() -> AccountId {
    AccountId::try_from("live").unwrap()
}

fn nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos()
}

/// A chain message: `name`'s Message-ID, replying to `reply` when given.
fn chained(name: &str, reply: Option<&str>, run: u128) -> RawMime {
    let id = |n: &str| format!("<{n}-{run}@example.com>");
    let reply = reply
        .map(|r| format!("In-Reply-To: {}\r\n", id(r)))
        .unwrap_or_default();
    RawMime::new(format!(
        "From: Sender <sender@example.com>\r\n\
         To: Receiver <receiver@example.com>\r\n\
         Subject: chain {run}\r\n\
         Message-ID: {}\r\n\
         {reply}\
         Date: Mon, 01 Jan 2024 10:00:00 +0000\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\
         \r\n\
         The {name} of the chain.\r\n",
        id(name)
    ))
}

async fn folder(provider: &JmapProvider, name: String) -> MailboxId {
    provider
        .edit_mailbox(&account(), &MailboxEdit::create(name, None))
        .await
        .expect("create a scratch folder")
        .mailbox
        .expect("the create names its folder")
}

/// The account's messages once the chain's ids hold still: the server may give a message its new
/// id a moment after the import answered, so two listings a second apart must agree.
async fn settled(provider: &JmapProvider, subject: &str) -> Vec<Message> {
    let list = || async {
        let SyncUpdate::Snapshot { objects, .. } = provider
            .sync_email(&account(), None)
            .await
            .expect("a snapshot")
            .update
        else {
            panic!("no cursor gives a snapshot");
        };
        objects
    };
    let keys = |objects: &[Message]| -> Vec<ProviderKey> {
        let mut keys: Vec<_> = objects
            .iter()
            .filter(|m| m.envelope.subject.as_deref() == Some(subject))
            .map(|m| m.id.key().clone())
            .collect();
        keys.sort();
        keys
    };
    let mut before = list().await;
    for _ in 0..20 {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        let now = list().await;
        if keys(&now).len() == 3 && keys(&now) == keys(&before) {
            return now;
        }
        before = now;
    }
    panic!("the chain's listing did not settle in 20 s");
}

/// Imports the chain in `order` (each into the folder named beside it) and answers, per
/// message, the key the import gave and the key the account lists it under afterwards.
async fn import_in_order(
    provider: &JmapProvider,
    order: &[(&str, &MailboxId)],
    run: u128,
) -> BTreeMap<String, (ProviderKey, Option<ProviderKey>)> {
    let importer = provider.mail_importer().expect("an importer");
    let reply = |name: &str| match name {
        "middle" => Some("oldest"),
        "newest" => Some("middle"),
        _ => None,
    };
    let mut answered = BTreeMap::new();
    for (name, into) in order {
        let message = MessageImport::new(
            chained(name, reply(name), run),
            Memberships::of_one((*into).clone()),
        );
        let answer = importer
            .import_messages(&account(), &[message])
            .await
            .remove(0)
            .expect("imported");
        answered.insert((*name).to_owned(), answer.key.expect("JMAP names the key"));
    }
    let subject = format!("chain {run}");
    let objects = settled(provider, &subject).await;
    let listed: Vec<_> = objects
        .iter()
        .filter(|m| m.envelope.subject.as_deref() == Some(subject.as_str()))
        .collect();
    assert_eq!(listed.len(), 3, "the three, listed once each");
    answered
        .into_iter()
        .map(|(name, key)| {
            let now = listed
                .iter()
                .find(|m| {
                    m.envelope.message_id[0]
                        .as_str()
                        .starts_with(&format!("{name}-"))
                })
                .map(|m| m.id.key().clone());
            eprintln!("{name}: imported as {key:?}, listed as {now:?}");
            (name, (key, now))
        })
        .collect()
}

#[tokio::test]
async fn live_a_thread_merge_changes_an_imported_emails_id() {
    let Some(harness) = Harness::from_env() else {
        eprintln!("skipping live_email_id_stability: STALWART_HTTP_ADDR unset");
        return;
    };
    harness
        .wait_until_ready(std::time::Duration::from_secs(30))
        .expect("harness ready");
    let (user, password) = harness.scratch[1].auth();
    let provider = JmapProvider::connect(JmapConfig::new(
        format!("http://{}", harness.http_addr),
        Credentials::basic(user, password),
        engine_http::test_server::user_agent(),
    ))
    .await
    .expect("connect");
    let run = nanos();
    let a = folder(&provider, format!("Id stability A {run}")).await;
    let b = folder(&provider, format!("Id stability B {run}")).await;
    let checked = AssertUnwindSafe(async {
        // Control: oldest first, each joining the thread before it.
        let calm = import_in_order(
            &provider,
            &[("oldest", &a), ("middle", &a), ("newest", &a)],
            run,
        )
        .await;
        for (name, (key, now)) in &calm {
            assert_eq!(now.as_ref(), Some(key), "{name} keeps its id");
        }
        // Newest, oldest, then the middle one that joins the two threads.
        let merged = import_in_order(
            &provider,
            &[("newest", &a), ("oldest", &b), ("middle", &a)],
            run + 1,
        )
        .await;
        let changed: Vec<_> = merged
            .iter()
            .filter(|(_, (key, now))| now.as_ref() != Some(key))
            .map(|(name, _)| name.as_str())
            .collect();
        assert_eq!(
            changed,
            ["oldest"],
            "STALWART-17: the merge re-ids a message"
        );
    })
    .catch_unwind()
    .await;
    for target in [a, b] {
        provider
            .edit_mailbox(&account(), &MailboxEdit::Delete { target })
            .await
            .expect("delete a scratch folder");
    }
    if let Err(failed) = checked {
        resume_unwind(failed);
    }
}
