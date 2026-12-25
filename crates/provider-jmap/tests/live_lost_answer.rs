//! Gated live integration: a send and an import that Stalwart carried out, whose answer the
//! client never got or got as a server error.
//!
//! The offline suite answers from a script, so it cannot show that the write was made. Here the
//! client reaches the harness through a proxy that lets the server finish the request, then
//! drops its answer, cuts it short or puts a `500` or `503` in its place. What the account then
//! holds is counted on a connection of its own, which the proxy never sees.
//!
//! Each case then does what follows in use: the outbox is drained once every backoff is over, and
//! an import answered "not stored" is sent again. Either would leave a second message.
//!
//! The scratch account `bob@` sends to itself, and `carol@` imports into a folder of its own;
//! both remove what they made.
//!
//! ```sh
//! STALWART_HTTP_ADDR=127.0.0.1:18080 \
//!   cargo test -p provider-jmap --all-features --test live_lost_answer -- --nocapture
//! ```

#![cfg(feature = "import")]

use core::time::Duration;
use std::{
    panic::{AssertUnwindSafe, resume_unwind},
    sync::atomic::Ordering,
};

use engine_core::{
    ids::{MailboxId, MessageIdHeader},
    mail::{EmailAddress, MailboxRole, Message},
    membership::Memberships,
    raw::RawMime,
    sync::SyncUpdate,
};
use engine_provider::{Draft, MailboxEdit, MailboxWrites, Provider, import::MessageImport};
use engine_store::{ManualClock, PendingOpState, StoreRead, WorkerId};
use engine_sync::{IgnoreCommits, StreamTuning, SyncError, drain_outbox, submit_mail, sync_mail};
use futures_util::FutureExt;
use provider_jmap::JmapProvider;
use stalwart_harness::Harness;
use store_sqlite::SqliteStore;
use tokio::sync::Mutex;

mod lost_answer;
use lost_answer::{Hold, Instead, TTL, account, connect, harness, nanos, proxy, proxy_holding};

const FAILED: Instead = Instead::Error("500 Internal Server Error");
const UNAVAILABLE: Instead = Instead::Error("503 Service Unavailable");

/// Whose turn it is on each scratch account. The server answers four requests of one account at
/// once and refuses the fifth, five tests send from `bob@`, and the request whose answer is lost
/// has to be carried out the first time.
static TURNS: [Mutex<()>; 2] = [const { Mutex::const_new(()) }; 2];

/// Every message of the account whose `Message-ID` is `id`.
async fn copies(direct: &JmapProvider, id: &str) -> Vec<Message> {
    let SyncUpdate::Snapshot { objects, .. } =
        direct.sync_email(&account(), None).await.unwrap().update
    else {
        panic!("a cursorless sync is a snapshot");
    };
    objects
        .into_iter()
        .filter(|m| m.envelope.message_id.iter().any(|own| own.as_str() == id))
        .collect()
}

async fn sent_mailbox(direct: &JmapProvider) -> MailboxId {
    let SyncUpdate::Snapshot { objects, .. } = direct
        .sync_mailboxes(&account(), None)
        .await
        .unwrap()
        .update
    else {
        panic!("a cursorless folder sync is a snapshot");
    };
    objects
        .into_iter()
        .find(|m| m.role == Some(MailboxRole::Sent))
        .expect("a Sent mailbox")
        .id
}

/// A send whose answer is lost goes once, waits for confirmation, and its copy settles it.
#[allow(
    clippy::cognitive_complexity,
    reason = "one live scenario from a lost answer to the settled send; the order of its checks \
              is what it proves"
)]
async fn a_send_goes_once(instead: Instead) {
    let Some(harness) = harness() else { return };
    let _turn = TURNS[0].lock().await;
    let bob = &harness.scratch[0];
    let direct = connect(&format!("http://{}", harness.http_addr), bob.auth()).await;
    let sent = sent_mailbox(&direct).await;
    let id = format!("lost-answer-{}@test.local", nanos());
    let (through, submitted) =
        proxy(harness.http_addr.clone(), "EmailSubmission/set", instead).await;
    let provider = connect(&through, bob.auth()).await;
    let clock = ManualClock::new("2026-01-02T03:04:05Z".parse().unwrap());
    let store = SqliteStore::open_in_memory(clock.clone()).unwrap();
    let draft = Draft::new(
        MessageIdHeader::new(&id).unwrap(),
        EmailAddress::new(&bob.address),
        vec![EmailAddress::new(&bob.address)],
        "Lost answer",
        "Body",
    );
    let worker = || WorkerId::new("live");
    let outcome = submit_mail(&provider, &store, &account(), worker(), TTL, &draft).await;
    clock.advance(Duration::from_hours(48));
    drain_outbox(&provider, &store, &account(), worker(), TTL)
        .await
        .unwrap();
    let parked = state(&store).await;

    // Delivery follows the answer; a second one would follow the first as closely.
    for _ in 0..20 {
        if copies(&direct, &id).await.len() > 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    let held = copies(&direct, &id).await;
    let filed = held.iter().filter(|m| m.mailboxes.contains(&sent)).count();
    sync_mail(
        core::slice::from_ref(&direct),
        &store,
        &account(),
        worker(),
        TTL,
        StreamTuning::new(0, 0),
        &IgnoreCommits,
    )
    .await;
    let settled = state(&store).await;
    for copy in &held {
        let _ = direct.delete_draft(&account(), copy.id.key()).await;
    }

    let submitted = submitted.load(Ordering::SeqCst);
    eprintln!(
        "{instead:?}: submitted {submitted}, filed {filed}, received {}, {parked:?} then {settled:?}",
        held.len() - filed
    );
    let Err(SyncError::Provider(err)) = outcome else {
        panic!("{instead:?}: not the provider's failure");
    };
    assert!(err.requires_confirmation(), "{instead:?}: {err}");
    assert_eq!(submitted, 1, "{instead:?}: submitted once");
    assert_eq!(filed, 1, "{instead:?}: filed in Sent once");
    assert_eq!(held.len() - filed, 1, "{instead:?}: received once");
    assert_eq!(
        parked,
        Some(PendingOpState::NeedsConfirmation),
        "{instead:?}"
    );
    assert!(
        matches!(settled, None | Some(PendingOpState::Succeeded)),
        "{instead:?}: its copy in Sent settles it: {settled:?}"
    );
}

/// The server files the copy and a sync stores it while the send still waits for its answer, which
/// then never comes. No later delta brings that copy again, so the store's own is what settles it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_a_copy_synced_before_the_answer_was_lost_settles_the_send() {
    let Some(harness) = harness() else { return };
    let _turn = TURNS[0].lock().await;
    let bob = &harness.scratch[0];
    let direct = connect(&format!("http://{}", harness.http_addr), bob.auth()).await;
    let id = format!("copy-first-{}@test.local", nanos());
    let hold = Hold::default();
    let (through, submitted) = proxy_holding(
        harness.http_addr.clone(),
        "EmailSubmission/set",
        Instead::Nothing,
        Some(hold.clone()),
    )
    .await;
    let provider = connect(&through, bob.auth()).await;
    let store =
        SqliteStore::open_in_memory(ManualClock::new("2026-01-02T03:04:05Z".parse().unwrap()))
            .unwrap();
    let draft = Draft::new(
        MessageIdHeader::new(&id).unwrap(),
        EmailAddress::new(&bob.address),
        vec![EmailAddress::new(&bob.address)],
        "Lost answer",
        "Body",
    );
    let worker = || WorkerId::new("live");
    let synced_meanwhile = async {
        hold.carried_out().await;
        let report = sync_mail(
            core::slice::from_ref(&direct),
            &store,
            &account(),
            worker(),
            TTL,
            StreamTuning::new(0, 0),
            &IgnoreCommits,
        )
        .await;
        let during = state(&store).await;
        hold.release();
        (report.is_ok(), during)
    };
    let account = account();
    let (outcome, (synced, during)) = tokio::join!(
        submit_mail(&provider, &store, &account, worker(), TTL, &draft),
        synced_meanwhile
    );
    let settled = state(&store).await;
    // The delivered message can follow the copy by a moment.
    tokio::time::sleep(Duration::from_secs(2)).await;
    for copy in copies(&direct, &id).await {
        let _ = direct.delete_draft(&account, copy.id.key()).await;
    }

    assert!(synced);
    assert_eq!(during, Some(PendingOpState::InFlight), "synced mid-send");
    let sent = outcome.expect("its copy says it went");
    assert!(sent.sent_copy.is_filed());
    assert_eq!(settled, None, "nothing is left waiting");
    assert_eq!(submitted.load(Ordering::SeqCst), 1);
}

async fn state(store: &SqliteStore<ManualClock>) -> Option<PendingOpState> {
    let rows = store.list_pending_ops(account()).await.unwrap();
    rows.first().map(|row| row.state)
}

/// An import whose answer is lost stores its message once, and is not called failed.
async fn an_import_stores_once(instead: Instead) {
    let Some(harness) = harness() else { return };
    let _turn = TURNS[1].lock().await;
    let carol = &harness.scratch[1];
    let direct = connect(&format!("http://{}", harness.http_addr), carol.auth()).await;
    let folder = direct
        .edit_mailbox(
            &account(),
            &MailboxEdit::create(format!("Lost answer {}", nanos()), None),
        )
        .await
        .expect("create a scratch folder")
        .mailbox
        .expect("the create names its folder");
    let checked = AssertUnwindSafe(import(&harness, &direct, &folder, instead))
        .catch_unwind()
        .await;
    direct
        .edit_mailbox(&account(), &MailboxEdit::Delete { target: folder })
        .await
        .expect("delete the scratch folder");
    if let Err(failed) = checked {
        resume_unwind(failed);
    }
}

async fn import(harness: &Harness, direct: &JmapProvider, folder: &MailboxId, instead: Instead) {
    let id = format!("lost-import-{}@test.local", nanos());
    let (through, requests) = proxy(harness.http_addr.clone(), "Email/import", instead).await;
    let provider = connect(&through, harness.scratch[1].auth()).await;
    let importer = provider.mail_importer().expect("a writable mail account");
    let raw = format!(
        "From: a@test.local\r\nTo: b@test.local\r\nSubject: Lost\r\nMessage-ID: <{id}>\r\n\r\nBody\r\n"
    );
    let batch = [MessageImport::new(
        RawMime::new(raw),
        Memberships::new([folder.clone()]).unwrap(),
    )];
    let mut answers = importer.import_messages(&account(), &batch).await;
    let first = answers.remove(0).expect_err("the answer was lost");
    if first.is_retryable() {
        let _ = importer.import_messages(&account(), &batch).await;
    }

    let held = copies(direct, &id).await.len();
    let requests = requests.load(Ordering::SeqCst);
    eprintln!("{instead:?}: imported {requests}, held {held}, {first}");
    assert!(first.requires_confirmation(), "{instead:?}: {first}");
    assert_eq!(requests, 1, "{instead:?}: imported once");
    assert_eq!(held, 1, "{instead:?}: held once");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_a_send_whose_answer_was_dropped() {
    a_send_goes_once(Instead::Nothing).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_an_import_whose_answer_was_dropped() {
    an_import_stores_once(Instead::Nothing).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_a_send_whose_answer_was_cut_short() {
    a_send_goes_once(Instead::HalfOfIt).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_an_import_whose_answer_was_cut_short() {
    an_import_stores_once(Instead::HalfOfIt).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_a_send_whose_answer_became_a_500() {
    a_send_goes_once(FAILED).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_an_import_whose_answer_became_a_500() {
    an_import_stores_once(FAILED).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_a_send_whose_answer_became_a_503() {
    a_send_goes_once(UNAVAILABLE).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_an_import_whose_answer_became_a_503() {
    an_import_stores_once(UNAVAILABLE).await;
}
