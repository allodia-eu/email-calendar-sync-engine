//! Gated live integration: `MessageDetail::Identity` against every configured IMAP server.
//!
//! A scratch folder is created for the run and deleted after it. The first test lists it under
//! `Full` and under `Identity` and checks that what `Identity` promises (id, mailboxes, keywords,
//! arrival time, size, `Message-ID`) is exactly what `Full` reports, and that nothing a person
//! wrote comes back. The second times a whole-folder listing under each detail, when
//! `IMAP_DETAIL_BENCH_MESSAGES` names how many messages to plant; it prints counts and seconds
//! only. Skips per server when its address variable is unset.

#![cfg(feature = "import")]

#[path = "common/imap_live.rs"]
mod imap_live;

use std::{
    panic::{AssertUnwindSafe, resume_unwind},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use engine_core::{
    ids::{AccountId, MailboxId},
    mail::{Keyword, Message, MessageMetadata, SystemKeyword},
    membership::Memberships,
    raw::RawMime,
    sync::{MailboxWindows, SyncWindow},
    time::UtcDateTime,
};
use engine_provider::{
    MailboxEdit, MailboxWrites, MessageDetail, Provider,
    import::{MailImporter, MessageImport},
};
use futures_util::{FutureExt, StreamExt};
use imap_live::{DOVECOT_REV1, DOVECOT_REV2, LiveProvider, Server, connect_to};

const STALWART_SCRATCH: Server = Server {
    label: "stalwart",
    addr_var: "STALWART_IMAP_ADDR",
    account: "carol@test.local",
    password: "harness-carol-pw",
};

const SERVERS: [Server; 3] = [STALWART_SCRATCH, DOVECOT_REV1, DOVECOT_REV2];

fn account() -> AccountId {
    AccountId::try_from("live-detail").unwrap()
}

fn run_id() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos()
}

/// A message with a subject, several recipients and a body of about `bytes`, as mail has them.
fn raw(index: usize, run: u128, bytes: usize) -> RawMime {
    let body = "Planted for the detail run.\r\n".repeat(bytes / 29 + 1);
    RawMime::new(format!(
        "From: Sender {index} <sender{index}@example.com>\r\n\
         To: A <a{index}@example.com>, B <b{index}@example.com>, C <c{index}@example.com>\r\n\
         Cc: D <d{index}@example.com>, E <e{index}@example.com>\r\n\
         Subject: Detail {index}\r\nMessage-ID: <detail-{index}-{run}@example.com>\r\n\
         MIME-Version: 1.0\r\nContent-Type: text/plain\r\n\r\n{body}"
    ))
}

/// Creates a folder for the run, runs `body` in it, and deletes it however `body` ends.
async fn in_scratch_folder<F, Fut>(server: &Server, test: &str, body: F)
where
    F: FnOnce(MailboxId) -> Fut,
    Fut: Future<Output = ()>,
{
    let Some(admin) = connect_to(server, "INBOX", test).await else {
        return;
    };
    let label = server.label;
    let created = admin
        .edit_mailbox(
            &account(),
            &MailboxEdit::create(format!("Detail {}", run_id()), None),
        )
        .await
        .unwrap_or_else(|err| panic!("create the folder on {label}: {err}"));
    let folder = created.mailbox.expect("the create names its folder");
    let checked = AssertUnwindSafe(body(folder.clone())).catch_unwind().await;
    admin
        .edit_mailbox(&account(), &MailboxEdit::Delete { target: folder })
        .await
        .unwrap_or_else(|err| panic!("delete the folder on {label}: {err}"));
    if let Err(failed) = checked {
        resume_unwind(failed);
    }
}

async fn plant(provider: &LiveProvider, folder: &MailboxId, count: usize, bytes: usize) {
    let run = run_id();
    for start in (0..count).step_by(200) {
        let batch: Vec<MessageImport> = (start..count.min(start + 200))
            .map(|index| {
                let at = format!("2026-0{}-1{}T09:00:00Z", 1 + index % 9, index % 9);
                let mut metadata =
                    MessageMetadata::default().with_received_at(at.parse::<UtcDateTime>().unwrap());
                if index % 2 == 0 {
                    metadata = metadata.with_keyword(Keyword::system(SystemKeyword::Seen));
                }
                if index % 5 == 0 {
                    metadata = metadata.with_keyword(Keyword::system(SystemKeyword::Flagged));
                }
                MessageImport::new(raw(index, run, bytes), Memberships::of_one(folder.clone()))
                    .with_metadata(metadata)
            })
            .collect();
        for answer in provider.import_messages(&account(), &batch).await {
            answer.unwrap_or_else(|err| panic!("plant: {err}"));
        }
    }
}

/// One whole-folder listing, as a host's first pass runs it.
async fn list(provider: &LiveProvider) -> Vec<Message> {
    let account = account();
    let mut stream = provider.stream_email(
        &account,
        None,
        MailboxWindows::from(SyncWindow::full()),
        512,
        0,
    );
    let mut messages = Vec::new();
    while let Some(chunk) = stream.next().await {
        messages.extend(chunk.expect("a listing chunk").changed);
    }
    messages.sort_by(|a, b| a.id.as_str().cmp(b.id.as_str()));
    messages
}

#[tokio::test]
async fn identity_reports_what_full_does_for_the_fields_it_promises() {
    for server in &SERVERS {
        in_scratch_folder(
            server,
            "identity_reports_what_full_does_for_the_fields_it_promises",
            async |folder| {
                let Some(full) = connect_to(server, folder.as_str(), "full").await else {
                    return;
                };
                let identity = connect_to(server, folder.as_str(), "identity")
                    .await
                    .unwrap()
                    .with_message_detail(MessageDetail::Identity);
                plant(&full, &folder, 12, 600).await;

                let (full_rows, identity_rows) = (list(&full).await, list(&identity).await);

                let label = server.label;
                assert_eq!(full_rows.len(), 12, "{label}");
                assert_eq!(identity_rows.len(), 12, "{label}");
                for (whole, thin) in full_rows.iter().zip(&identity_rows) {
                    assert_eq!(thin.id, whole.id, "{label}");
                    assert_eq!(thin.mailboxes, whole.mailboxes, "{label}");
                    assert_eq!(thin.keywords, whole.keywords, "{label}");
                    assert_eq!(thin.received_at, whole.received_at, "{label}");
                    assert!(thin.received_at.is_some(), "{label}");
                    assert_eq!(thin.size, whole.size, "{label}");
                    assert!(thin.size.is_some(), "{label}");
                    assert_eq!(
                        thin.envelope.message_id, whole.envelope.message_id,
                        "{label}"
                    );
                    assert_eq!(thin.envelope.message_id.len(), 1, "{label}");
                    assert!(whole.envelope.subject.is_some(), "{label}");
                    assert_eq!(thin.envelope.subject, None, "{label}");
                    assert_eq!(thin.envelope.from, Vec::new(), "{label}");
                    assert_eq!(thin.envelope.to, Vec::new(), "{label}");
                    assert_eq!(thin.envelope.cc, Vec::new(), "{label}");
                }
            },
        )
        .await;
    }
}

#[tokio::test]
async fn timing_of_a_whole_folder_listing_under_each_detail() {
    let Ok(count) = std::env::var("IMAP_DETAIL_BENCH_MESSAGES") else {
        eprintln!("skipping the timing: IMAP_DETAIL_BENCH_MESSAGES unset");
        return;
    };
    let count: usize = count.parse().expect("a message count");
    for server in &SERVERS {
        in_scratch_folder(server, "timing", async |folder| {
            let Some(provider) = connect_to(server, folder.as_str(), "timing").await else {
                return;
            };
            plant(&provider, &folder, count, 3000).await;
            let identity = connect_to(server, folder.as_str(), "timing")
                .await
                .unwrap()
                .with_message_detail(MessageDetail::Identity);
            for round in 1..=4 {
                for (name, provider) in [("full", &provider), ("identity", &identity)] {
                    let started = Instant::now();
                    let listed = list(provider).await.len();
                    println!(
                        "TIMING {} {name} messages={listed} round={round} seconds={:.2}",
                        server.label,
                        started.elapsed().as_secs_f64()
                    );
                }
            }
        })
        .await;
    }
}
