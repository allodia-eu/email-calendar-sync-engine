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
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use engine_core::{
    ids::{AccountId, MailboxId, MessageIdHeader},
    mail::{EmailAddress, MailboxRole, Message},
    membership::Memberships,
    raw::RawMime,
    sync::SyncUpdate,
};
use engine_provider::{
    Draft, MailEdit, MailboxEdit, MailboxWrites, Provider, import::MessageImport,
};
use engine_store::{ManualClock, PendingOpState, StoreRead, WorkerId};
use engine_sync::{IgnoreCommits, StreamTuning, SyncError, drain_outbox, submit_mail, sync_mail};
use futures_util::FutureExt;
use provider_jmap::{Credentials, JmapConfig, JmapProvider};
use stalwart_harness::Harness;
use store_sqlite::SqliteStore;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

const TTL: Duration = Duration::from_mins(5);

/// What the client gets in place of the server's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Instead {
    Nothing,
    HalfOfIt,
    Error(&'static str),
}

const FAULTS: [Instead; 4] = [
    Instead::Nothing,
    Instead::HalfOfIt,
    Instead::Error("500 Internal Server Error"),
    Instead::Error("503 Service Unavailable"),
];

fn account() -> AccountId {
    AccountId::try_from("live").unwrap()
}

fn nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos()
}

async fn connect(base: &str, (user, password): (&str, &str)) -> JmapProvider {
    JmapProvider::connect(JmapConfig::new(
        base,
        Credentials::basic(user, password),
        engine_http::test_server::user_agent(),
    ))
    .await
    .expect("connect")
}

/// A proxy to `upstream` that answers the first request naming `method` as `instead` says, once
/// the server has answered it in full, and passes every other exchange through. Its origin, and
/// how many requests named `method`.
async fn proxy(
    upstream: String,
    method: &'static str,
    instead: Instead,
) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&seen);
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            tokio::spawn(exchange(
                client,
                upstream.clone(),
                method,
                instead,
                Arc::clone(&count),
            ));
        }
    });
    (origin, seen)
}

/// One request and its answer, on a connection to each side that ends with it.
async fn exchange(
    mut client: TcpStream,
    upstream: String,
    method: &str,
    instead: Instead,
    count: Arc<AtomicUsize>,
) {
    let Some(request) = whole_request(&mut client).await else {
        return;
    };
    let text = String::from_utf8_lossy(&request);
    let first = text.contains(method) && count.fetch_add(1, Ordering::SeqCst) == 0;

    let mut server = TcpStream::connect(&upstream).await.unwrap();
    server.write_all(&request).await.unwrap();
    let mut answer = Vec::new();
    server.read_to_end(&mut answer).await.unwrap();
    assert!(!answer.is_empty(), "the server answered");
    if first {
        assert!(
            answer.starts_with(b"HTTP/1.1 200"),
            "the server carried the request out: {}",
            String::from_utf8_lossy(&answer)
        );
        match instead {
            Instead::Nothing => answer.clear(),
            Instead::HalfOfIt => answer.truncate(answer.len() / 2 + head_end(&answer).unwrap() / 2),
            Instead::Error(status) => {
                answer =
                    format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .into_bytes();
            }
        }
    }
    let _ = client.write_all(&answer).await;
    let _ = client.shutdown().await;
}

/// The length of a message's head, its blank line included.
fn head_end(bytes: &[u8]) -> Option<usize> {
    bytes
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|at| at + 4)
}

/// The next request, asking for its connection to be closed after the answer, so the answer ends
/// where the connection does.
async fn whole_request(client: &mut TcpStream) -> Option<Vec<u8>> {
    let mut request = Vec::new();
    let mut chunk = vec![0_u8; 64 * 1024];
    loop {
        if let Some(head) = head_end(&request) {
            let text = String::from_utf8_lossy(&request[..head]).to_ascii_lowercase();
            let body = text
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .map_or(0, |length| length.trim().parse::<usize>().unwrap());
            if request.len() >= head + body {
                let line = request.windows(2).position(|w| w == b"\r\n").unwrap() + 2;
                request.splice(line..line, *b"Connection: close\r\n");
                return Some(request);
            }
        }
        match client.read(&mut chunk).await {
            Ok(0) | Err(_) => return None,
            Ok(read) => request.extend_from_slice(&chunk[..read]),
        }
    }
}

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

fn harness() -> Option<Harness> {
    let Some(harness) = Harness::from_env() else {
        eprintln!("skipping live_lost_answer: STALWART_HTTP_ADDR unset");
        return None;
    };
    harness
        .wait_until_ready(Duration::from_secs(30))
        .expect("harness ready");
    Some(harness)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_a_send_whose_answer_was_lost_goes_once_and_its_copy_settles_it() {
    let Some(harness) = harness() else { return };
    let bob = &harness.scratch[0];
    let direct = connect(&format!("http://{}", harness.http_addr), bob.auth()).await;
    let sent = sent_mailbox(&direct).await;
    for (case, instead) in FAULTS.into_iter().enumerate() {
        let id = format!("lost-answer-{}-c{case}@test.local", nanos());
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
            let _ = direct
                .edit_mail(&account(), &MailEdit::delete(copy.id.key().clone()))
                .await;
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
}

async fn state(store: &SqliteStore<ManualClock>) -> Option<PendingOpState> {
    let rows = store.list_pending_ops(account()).await.unwrap();
    rows.first().map(|row| row.state)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_an_import_whose_answer_was_lost_is_stored_once_and_not_called_failed() {
    let Some(harness) = harness() else { return };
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
    let checked = AssertUnwindSafe(imports(&harness, &direct, &folder))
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

async fn imports(harness: &Harness, direct: &JmapProvider, folder: &MailboxId) {
    for (case, instead) in FAULTS.into_iter().enumerate() {
        let id = format!("lost-import-{}-c{case}@test.local", nanos());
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
}
