//! Records a store file whose outbox holds sends that were attempted and are still waiting:
//! `store-sqlite/tests/fixtures/queued_sends.db`, with the manifest `queued_sends.json` beside it.
//! `store-sqlite/tests/queued_sends.rs` opens it, and the README there says what it holds.
//!
//! Everything goes through [`submit_mail`] and the real adapter, against the Stalwart harness: two
//! sends the server carried out and a proxy answered with a server error, and one that met no
//! server at all. No row is written by hand.
//!
//! Ignored, because it overwrites the files, and because an engine that holds such a send for
//! confirmation cannot record it: run it on one that does not. The scratch account sends to
//! itself, and what arrives is destroyed at the end:
//!
//! ```sh
//! STALWART_HTTP_ADDR=127.0.0.1:18080 \
//!   cargo test -p provider-jmap --test record_queued_sends -- --ignored
//! ```

use core::time::Duration;

use engine_core::{
    ids::{AccountId, MessageIdHeader},
    mail::EmailAddress,
};
use engine_provider::Draft;
use engine_store::{ManualClock, PendingOpState, StoreRead, WorkerId};
use engine_sync::submit_mail;
use provider_jmap::JmapProvider;
use serde_json::{Value, json};
use stalwart_harness::Harness;
use store_sqlite::SqliteStore;

#[allow(
    dead_code,
    reason = "shared with the live suites, which hold an answer back too"
)]
mod lost_answer;
mod recorder;

use lost_answer::{Instead, TTL, connect, proxy};
use recorder::{Link, engine_revision, refuse_a_real_mailbox, root, server_image};

/// The schema the committed file has.
const SCHEMA_VERSION: u32 = 28;

/// Starts every subject sent. No other suite's marker contains it.
const MARKER: &str = "queuedsends";

fn draft(address: &str, name: &str) -> Draft {
    Draft::new(
        MessageIdHeader::new(format!("{MARKER}-{name}@test.local")).expect("a Message-ID"),
        EmailAddress::new(address),
        vec![EmailAddress::new(address)],
        format!("{MARKER} {name}"),
        "Sent by the recorder to the account it is sent from.",
    )
}

fn sweep(harness: &Harness) {
    let auth = harness.scratch[0].auth();
    let sent = harness.emails_with_subject_as(auth, MARKER).expect("query");
    harness.destroy_emails_as(auth, &sent).expect("destroy");
}

/// Sends `name` over `provider`, and says what the outbox and the server hold afterwards.
async fn send(
    harness: &Harness,
    store: &SqliteStore<ManualClock>,
    account: &AccountId,
    provider: &JmapProvider,
    name: &str,
    how: &str,
) -> Value {
    let bob = &harness.scratch[0];
    let draft = draft(&bob.address, name);
    submit_mail(
        provider,
        store,
        account,
        WorkerId::new("recorder"),
        TTL,
        &draft,
    )
    .await
    .expect_err("no answer said it went");
    let outbox = store
        .list_pending_ops(account.clone())
        .await
        .expect("outbox");
    let row = outbox.last().expect("the send waits");
    assert_eq!(row.state, PendingOpState::Pending, "{row:?}");
    // The delivered copy follows the Sent copy by a moment.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let subject = format!("{MARKER} {name}");
    let held = harness
        .emails_with_subject_as(bob.auth(), &subject)
        .expect("query");
    json!({
        "op": row.id,
        "how": how,
        "message_id": draft.message_id.as_str(),
        "attempts": row.attempts,
        "failure_class": row.failure_class,
        "next_attempt_at": row.next_attempt_at,
        "messages_on_the_server": held.len(),
    })
}

#[tokio::test]
#[ignore = "writes store-sqlite/tests/fixtures/queued_sends.db"]
async fn record_a_store_with_queued_sends() {
    let harness = Harness::from_env().expect("STALWART_HTTP_ADDR names the seeded harness");
    refuse_a_real_mailbox(&harness);
    harness
        .wait_until_ready(Duration::from_secs(30))
        .expect("harness ready");
    let revision = engine_revision();
    sweep(&harness);

    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("queued_sends.db");
    let clock = ManualClock::new("2026-12-22T09:00:00Z".parse().expect("instant"));
    let store = SqliteStore::open(&path, clock).expect("open");
    let account = AccountId::try_from("jmap").expect("account id");
    let schema = store.schema_status().await.expect("schema");
    assert_eq!(
        schema.version, SCHEMA_VERSION,
        "record this on an engine that writes the schema it is kept for"
    );

    let auth = harness.scratch[0].auth();
    let mut operations = Vec::new();
    for (name, status) in [
        ("answered 500", "500 Internal Server Error"),
        ("answered 503", "503 Service Unavailable"),
    ] {
        let (through, _) = proxy(
            harness.http_addr.clone(),
            "EmailSubmission/set",
            Instead::Error(status),
        )
        .await;
        let provider = connect(&through, auth).await;
        let how = format!("The server sent it; the client was answered {status}.");
        let name = name.replace(' ', "-");
        operations.push(send(&harness, &store, &account, &provider, &name, &how).await);
    }
    let link = Link::to(harness.http_addr.clone()).await;
    let cut = connect(&format!("http://{}", link.addr), auth).await;
    link.cut().await;
    let how = "Sent over a cut connection: it reached nothing.";
    operations.push(send(&harness, &store, &account, &cut, "unreachable", how).await);

    let manifest = json!({
        "engine_revision": revision,
        "schema_version": schema.version,
        "server": server_image(),
        "account": account,
        "operations": operations,
    });
    store.vacuum().await.expect("vacuum");
    drop(store);
    // A copy of the one file is the whole store only once its log is written back and gone.
    assert!(!path.with_extension("db-wal").exists(), "the log is open");
    let fixtures = root().join("crates/store-sqlite/tests/fixtures");
    std::fs::copy(&path, fixtures.join("queued_sends.db")).expect("copy");
    let mut text = serde_json::to_string_pretty(&manifest).expect("encode");
    text.push('\n');
    std::fs::write(fixtures.join("queued_sends.json"), text).expect("write");
    sweep(&harness);
}
