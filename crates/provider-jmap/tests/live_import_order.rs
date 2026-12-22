//! Gated live integration: whether the Stalwart harness stores the messages of one
//! `Email/import` in the order they stand in the request.
//!
//! RFC 8621 §4.8 promises no order, so this **reports** the order rather than asserting it. What
//! it asserts is that the measurement holds: every message was stored, and each is listed once.
//! JMAP names no order of creation, so the folder is read back over IMAP, where UIDs only grow
//! (`MailImporter::creation_mark`). The batch is past the counts at which a position gains a
//! digit, and carries no received dates, which could be taken for the order.
//!
//! It runs as the scratch account `carol@` and deletes the folder it creates whether it passes or
//! not. It is a file of its own because `live_import` reads the account-wide delta and counts
//! what it finds: Cargo runs two test binaries one after another, and two tests of one at once.
//!
//! ```sh
//! STALWART_HTTP_ADDR=127.0.0.1:18080 STALWART_IMAP_ADDR=127.0.0.1:11993 \
//!   cargo test -p provider-jmap --all-features --test live_import_order -- --nocapture
//! ```

#![cfg(feature = "import")]

#[path = "../../provider-imap/tests/common/imap_live.rs"]
mod imap_live;

use std::{
    panic::{AssertUnwindSafe, resume_unwind},
    time::{SystemTime, UNIX_EPOCH},
};

use engine_core::{
    ids::{AccountId, MailboxId},
    membership::Memberships,
    sync::SyncUpdate,
};
use engine_provider::{
    MailboxEdit, MailboxWrites, Provider,
    import::{MailImporter, MessageImport, conformance},
};
use futures_util::FutureExt;
use imap_live::{Server, connect_account_at};
use provider_jmap::{Credentials, JmapConfig, JmapProvider};
use stalwart_harness::Harness;

/// One request's worth, with one-, two- and three-digit positions.
const MESSAGES: usize = 120;

fn account() -> AccountId {
    AccountId::try_from("live").unwrap()
}

fn subject(n: usize) -> String {
    format!("order-{n}")
}

#[tokio::test]
async fn live_the_order_an_import_stores_its_batch_in_is_reported() {
    let Some(harness) = Harness::from_env() else {
        eprintln!("skipping live_import_order: STALWART_HTTP_ADDR unset");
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
    let run = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();

    let name = format!("Import order {run}");
    let folder = provider
        .edit_mailbox(&account(), &MailboxEdit::create(name.clone(), None))
        .await
        .expect("create a scratch folder")
        .mailbox
        .expect("the create names its folder");
    let checked = AssertUnwindSafe(import_and_report(&harness, &provider, &folder, &name, run))
        .catch_unwind()
        .await;
    provider
        .edit_mailbox(&account(), &MailboxEdit::Delete { target: folder })
        .await
        .expect("delete the scratch folder");
    if let Err(failed) = checked {
        resume_unwind(failed);
    }
}

async fn import_and_report(
    harness: &Harness,
    provider: &JmapProvider,
    folder: &MailboxId,
    name: &str,
    run: u128,
) {
    let batch: Vec<MessageImport> = (0..MESSAGES)
        .map(|n| {
            MessageImport::new(
                conformance::raw_message(&subject(n), run),
                Memberships::of_one(folder.clone()),
            )
        })
        .collect();
    let importer = provider
        .mail_importer()
        .expect("a writable mail account imports");
    let answers = importer.import_messages(&account(), &batch).await;
    assert_eq!(answers.len(), MESSAGES);
    for (n, answer) in answers.iter().enumerate() {
        assert!(answer.is_ok(), "message {n}: {answer:?}");
    }

    let carol = Server {
        label: "stalwart",
        addr_var: "STALWART_IMAP_ADDR",
        account: "carol@test.local",
        password: "harness-carol-pw",
    };
    let reader = connect_account_at(&carol, &harness.imap_addr)
        .await
        .provider(MailboxId::try_from(name).unwrap());
    let SyncUpdate::Snapshot { mut objects, .. } = reader
        .sync_email(&account(), None)
        .await
        .expect("list the folder")
        .update
    else {
        panic!("a first pass is a snapshot");
    };
    objects.sort_by(|a, b| {
        reader
            .creation_mark(a.id.key())
            .partial_cmp(&reader.creation_mark(b.id.key()))
            .expect("one folder, one validity")
    });
    // The position in the batch of each message, in the order the folder stored them.
    let stored: Vec<usize> = objects
        .iter()
        .map(|message| {
            let found = message.envelope.subject.as_deref().expect("a subject");
            (0..MESSAGES)
                .find(|n| found == subject(*n))
                .unwrap_or_else(|| panic!("not of this batch: {found}"))
        })
        .collect();
    let mut each_once = stored.clone();
    each_once.sort_unstable();
    assert_eq!(each_once, (0..MESSAGES).collect::<Vec<_>>());

    if stored.is_sorted() {
        eprintln!("REPORT: the batch of {MESSAGES} was stored in its own order");
    } else {
        eprintln!("REPORT: the batch of {MESSAGES} was stored in another order: {stored:?}");
    }
}
