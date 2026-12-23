//! Gated live integration: edits and imports the server refuses once the account has changed.
//!
//! The offline suite reads scripted refusals. Here the server compares the states: an import whose
//! answer was lost is delivered after the host has read the account and gone on, and must store
//! nothing.
//!
//! ```sh
//! STALWART_HTTP_ADDR=127.0.0.1:18080 \
//!   cargo test -p provider-jmap --all-features --test live_account_guards -- --nocapture
//! ```

#![cfg(feature = "import")]

use std::sync::atomic::Ordering;

use engine_core::{
    error::FailureClass, ids::ProviderKey, membership::Memberships, sync::SyncState,
};
use engine_provider::{
    Account, Checkpoint, MailEdit, MailEditReceipt, NotApplied, ProviderError, WriteEvidence,
    import::{GuardedImport, MessageImport, conformance::raw_message},
};
use provider_jmap::JmapAccount;
use serde_json::json;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
};

#[allow(dead_code, reason = "shared with the suites on sends and edits")]
mod lost_answer;
#[allow(dead_code, reason = "shared with the suites on the feed and lists")]
mod own_mailbox;
use lost_answer::{Instead, proxy, whole_request};
use own_mailbox::{OwnMailbox, at, finished};

async fn edit(
    jmap: &JmapAccount,
    edits: &[MailEdit],
    guard: &Checkpoint,
) -> WriteEvidence<MailEditReceipt> {
    let writes = jmap.mail_writes().unwrap();
    writes.edit(edits, Some(guard)).await
}

#[tokio::test]
async fn a_guarded_edit_is_applied_only_to_the_state_it_was_decided_on() {
    let Some(own) = OwnMailbox::new("guardedit") else {
        return;
    };
    let one = own.plant("inbox", "one", "2026-03-01T08:00:00Z");
    let two = own.plant("inbox", "two", "2026-03-01T09:00:00Z");
    let jmap = own.jmap().await;
    let has = |key: &ProviderKey, keyword: &str| own.mail()[key.as_str()].0.contains(keyword);

    // Each edit of the batch moves the state, and the next is guarded by where it left it.
    let read = at(&jmap, &own.state());
    let both = [&one, &two].map(|key| MailEdit::mark_seen(key.clone(), true));
    let evidence = edit(&jmap, &both, &read).await;
    let WriteEvidence::Partial(each) = evidence else {
        panic!("{evidence:?}");
    };
    let applied = |(_, evidence): &(ProviderKey, _)| matches!(evidence, WriteEvidence::Applied(_));
    assert!(each.iter().all(applied), "{each:?}");
    assert!(has(&one, "$seen") && has(&two, "$seen"));

    // Another client flags one: an edit decided before it changes neither.
    let read = at(&jmap, &own.state());
    own.update(&one, &json!({ "keywords/$flagged": true }));
    let before = own.mail();
    let unread = [MailEdit::mark_seen(two.clone(), false)];
    let evidence = edit(&jmap, &unread, &read).await;
    let stale = |evidence: &WriteEvidence<MailEditReceipt>| {
        matches!(evidence, WriteEvidence::Unapplied(NotApplied::Stale, _))
    };
    assert!(stale(&evidence), "{evidence:?}");
    assert_eq!(own.mail(), before);

    // Read again, it applies.
    let evidence = edit(&jmap, &unread, &at(&jmap, &own.state())).await;
    assert!(
        matches!(evidence, WriteEvidence::Applied(_)),
        "{evidence:?}"
    );
    assert!(!has(&two, "$seen"));
}

#[tokio::test]
async fn a_guarded_delete_is_refused_once_the_account_has_changed() {
    let Some(own) = OwnMailbox::new("guarddelete") else {
        return;
    };
    let gone = own.plant("trash", "gone", "2026-03-01T08:00:00Z");
    let other = own.plant("inbox", "other", "2026-03-01T09:00:00Z");
    let jmap = own.jmap().await;
    let delete = [MailEdit::delete(gone.clone())];
    let read = at(&jmap, &own.state());
    own.update(&other, &json!({ "keywords/$flagged": true }));
    let evidence = edit(&jmap, &delete, &read).await;
    assert!(
        matches!(evidence, WriteEvidence::Unapplied(NotApplied::Stale, _)),
        "{evidence:?}"
    );
    assert!(own.mail().contains_key(gone.as_str()));

    let evidence = edit(&jmap, &delete, &at(&jmap, &own.state())).await;
    assert!(
        matches!(evidence, WriteEvidence::Applied(_)),
        "{evidence:?}"
    );
    assert!(!own.mail().contains_key(gone.as_str()));
}

fn message(own: &OwnMailbox, subject: &str) -> MessageImport {
    let inbox = Memberships::of_one(own.mailbox("inbox"));
    MessageImport::new(raw_message(subject, 1), inbox)
}

async fn import(jmap: &JmapAccount, batch: &[MessageImport], guard: &SyncState) -> GuardedImport {
    let importer = jmap.importers().unwrap();
    assert!(importer.guards_imports());
    let account = jmap.info().account;
    importer.import_guarded(&account, batch, guard).await
}

fn refusal(imported: &GuardedImport) -> &ProviderError {
    let [answer] = &*imported.answers else {
        panic!("one answer: {imported:?}");
    };
    answer.as_ref().expect_err("not stored")
}

/// A proxy to the server that keeps the first `Email/import` from it, answering the client `504`,
/// and hands the request back to be delivered later.
async fn keeping_the_import(own: &OwnMailbox) -> (String, oneshot::Receiver<Vec<u8>>) {
    let upstream = own.upstream.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (keep, kept) = oneshot::channel();
    tokio::spawn(async move {
        let mut keep = Some(keep);
        while let Ok((mut client, _)) = listener.accept().await {
            let Some(request) = whole_request(&mut client).await else {
                continue;
            };
            let imports = String::from_utf8_lossy(&request).contains("Email/import");
            let answer = match keep.take_if(|_| imports) {
                Some(keep) => {
                    keep.send(request).unwrap();
                    b"HTTP/1.1 504 Gateway Timeout\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_vec()
                }
                None => deliver(&upstream, &request).await,
            };
            client.write_all(&answer).await.unwrap();
            client.shutdown().await.unwrap();
        }
    });
    (origin, kept)
}

/// The server's answer to `request`, whole.
async fn deliver(upstream: &str, request: &[u8]) -> Vec<u8> {
    let mut server = TcpStream::connect(upstream).await.unwrap();
    server.write_all(request).await.unwrap();
    let mut answer = Vec::new();
    server.read_to_end(&mut answer).await.unwrap();
    answer
}

/// An import that got no answer and has not reached the server, and the finished pass by which
/// its host learnt that it stored nothing.
async fn held_back(own: &OwnMailbox, batch: &[MessageImport]) -> (Vec<u8>, Checkpoint) {
    let jmap = own.jmap().await;
    let start = at(&jmap, &own.state());
    let (origin, kept) = keeping_the_import(own).await;
    let lost = import(&own.jmap_at(&origin).await, batch, start.state()).await;
    assert!(refusal(&lost).requires_confirmation(), "{lost:?}");
    assert_eq!(lost.next, None, "nothing to guard by before a new read");
    let read = finished(&jmap, Some(&start)).await;
    assert!(read.changes().changed.is_empty(), "{read:?}");
    (kept.await.unwrap(), read.to().clone())
}

async fn arrive_late(own: &OwnMailbox, request: &[u8]) {
    let before = own.mail();
    let answer = deliver(&own.upstream, request).await;
    let answer = String::from_utf8_lossy(&answer);
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    assert!(answer.contains("stateMismatch"), "{answer}");
    assert_eq!(own.mail(), before);
}

#[tokio::test]
async fn an_import_that_arrives_after_its_replay_stores_nothing() {
    let Some(own) = OwnMailbox::new("guardreplay") else {
        return;
    };
    let batch = [message(&own, "replayed")];
    let (late, read) = held_back(&own, &batch).await;
    let replay = import(&own.jmap().await, &batch, read.state()).await;
    assert!(replay.answers[0].is_ok(), "{replay:?}");
    let next = replay.next.expect("the state the import left");
    assert_eq!(next.as_str(), own.state());
    arrive_late(&own, &late).await;
    assert_eq!(own.mail().len(), 1);
}

#[tokio::test]
async fn an_import_that_arrives_after_another_change_stores_nothing() {
    let Some(own) = OwnMailbox::new("guardunrelated") else {
        return;
    };
    let batch = [message(&own, "overtaken")];
    let (late, read) = held_back(&own, &batch).await;
    own.plant("Filed", "unrelated", "2026-03-01T08:00:00Z");
    arrive_late(&own, &late).await;

    // The replay was decided before that change too: it is refused, and made after a new read.
    let jmap = own.jmap().await;
    let refused = import(&jmap, &batch, read.state()).await;
    assert_eq!(refusal(&refused).class(), FailureClass::Conflict);
    assert_eq!(refused.next, None);
    assert_eq!(own.mail().len(), 1, "the unrelated message alone");
    let read = finished(&jmap, Some(&read)).await;
    let made = import(&jmap, &batch, read.to().state()).await;
    assert!(made.answers[0].is_ok(), "{made:?}");
    assert_eq!(own.mail().len(), 2);
}

#[tokio::test]
async fn an_import_stored_before_a_server_error_is_found_and_not_made_again() {
    let Some(own) = OwnMailbox::new("guardstored") else {
        return;
    };
    let jmap = own.jmap().await;
    let start = at(&jmap, &own.state());
    let batch = [message(&own, "stored")];
    let failed = Instead::Error("500 Internal Server Error");
    let (origin, imports) = proxy(own.upstream.clone(), "Email/import", failed).await;
    let through = own.jmap_at(&origin).await;
    let lost = import(&through, &batch, start.state()).await;
    assert!(refusal(&lost).requires_confirmation(), "{lost:?}");
    assert_eq!(lost.next, None);
    assert_eq!(imports.load(Ordering::SeqCst), 1, "sent once");

    // Sent again without reading first, the guard refuses it.
    let again = import(&jmap, &batch, start.state()).await;
    assert_eq!(refusal(&again).class(), FailureClass::Conflict);

    let read = finished(&jmap, Some(&start)).await;
    let [stored] = &*read.changes().changed else {
        panic!("the import was stored: {read:?}");
    };
    assert_eq!(stored.envelope.subject.as_deref(), Some("stored"));
    assert_eq!(own.mail().len(), 1);
}
