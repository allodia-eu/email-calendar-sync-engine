//! Gated live integration: the IMAP CONDSTORE/QRESYNC incremental delta against the
//! Stalwart harness.
//!
//! Connects over implicit TLS (QRESYNC is negotiated on connect), snapshot-syncs the
//! dedicated `QResync` seed mailbox, then **mutates it on the server** — re-flags one
//! message and permanently expunges another via `edit_mail` — and runs a second sync.
//! Because the session is QRESYNC, that second sync is an incremental delta
//! (`CHANGEDSINCE`/`VANISHED`): it must reflect *both* the flag change and the expunge
//! in the store **without** a full re-snapshot. Detecting the expunge incrementally is
//! exactly what a non-QRESYNC delta cannot do, so a tombstoned message proves the path.
//!
//! Operates only on `QResync`, so it never disturbs the count-asserted INBOX/Archive/Projects.
//! It runs again on the same seed: it expunges a message it plants itself (over JMAP, so the
//! plant is not the IMAP path under test), and its flag target is the seed's baseline, a COPY
//! that shares its keywords with INBOX's and Archive's (one JMAP `Email`), so it clears that
//! flag before it starts and after it ends, panic or not. Skips with no `STALWART_IMAP_ADDR`.
//! Per the determinism rule, targets are chosen by harness-controlled **subject**, never by
//! server UID.

use core::time::Duration;
use std::{
    panic::{AssertUnwindSafe, resume_unwind},
    time::Duration as StdDuration,
};

use engine_core::{
    ids::{AccountId, MailboxId, ProviderKey},
    mail::SystemKeyword,
};
use engine_provider::{Credential, MailEdit, Provider};
use engine_store::{MailListRow, MailSelector, ManualClock, StoreRead, WorkerId};
use engine_sync::{IgnoreCommits, StreamTuning, sync_mail};
use futures_util::FutureExt;
use provider_imap::{ImapAccount, ImapConfig, ImapProvider};
use stalwart_harness::Harness;
use store_sqlite::SqliteStore;
use tokio_rustls::{TlsConnector, client::TlsStream};

type Store = SqliteStore<ManualClock>;
type Live = ImapProvider<TlsStream<tokio::net::TcpStream>>;

/// The subject of the message each run plants to expunge; contained in no other subject.
const EXPUNGE_TARGET: &str = "QRESYNC expunge target";
const BASELINE: &str = "Harness baseline message";

/// A TLS connector that accepts the harness's self-signed cert. Test-only; it never
/// touches a host trust store.
fn no_verify_connector() -> TlsConnector {
    engine_tls::TlsClientConfig::dangerous_accept_any().connector()
}

/// Connects an `ImapProvider` bound to `mailbox` (QRESYNC negotiated on connect).
async fn connect(harness: &Harness, mailbox: &str) -> Live {
    let host = harness
        .imap_addr
        .rsplit_once(':')
        .map_or("localhost", |(host, _)| host);
    let config = ImapConfig::new(
        harness.imap_addr.as_str(),
        host,
        Credential::password(harness.account.as_str(), harness.password.as_str()),
    );
    ImapAccount::connect(&config, no_verify_connector())
        .await
        .map(|account| account.provider(MailboxId::try_from(mailbox).unwrap()))
        .expect("connect IMAP")
}

/// The account's stored mail as **rows**, not payloads.
///
/// A keyword's home is the `message` row and its `keyword` memberships; the stored
/// payload is the provider's word on the message's *content* and deliberately carries
/// none of it. Reading a decoded payload here would assert that a flag never moved and
/// call it a pass.
async fn rows_in(store: &Store, account: &AccountId) -> Vec<MailListRow> {
    store
        .list_mail(
            core::slice::from_ref(account),
            MailSelector::Newest,
            usize::MAX,
        )
        .await
        .unwrap()
}

fn by_subject<'a>(rows: &'a [MailListRow], subject: &str) -> &'a MailListRow {
    rows.iter()
        .find(|r| r.mail.subject.as_deref() == Some(subject))
        .unwrap_or_else(|| panic!("no seeded message with subject {subject:?}"))
}

#[tokio::test]
async fn live_qresync_delta_reconciles_flag_changes_and_expunges() {
    let Some(harness) = Harness::from_env() else {
        eprintln!("skipping live_qresync_delta_...: STALWART_IMAP_ADDR unset");
        return;
    };
    harness
        .wait_until_ready(StdDuration::from_secs(30))
        .expect("harness ready");

    // An interrupted run leaves its plant behind; a second one would be two targets.
    let auth = (harness.account.as_str(), harness.password.as_str());
    let residue = harness
        .emails_with_subject_as(auth, EXPUNGE_TARGET)
        .expect("find an earlier run's plant");
    harness
        .destroy_emails_as(auth, &residue)
        .expect("destroy an earlier run's plant");
    harness
        .plant_email_in_as(auth, "QResync", EXPUNGE_TARGET)
        .expect("plant the message to expunge");

    let account = AccountId::try_from("imap-live-qresync").unwrap();
    let provider = connect(&harness, "QResync").await;
    let baseline = baseline_key(&provider, &account).await;

    // The flag goes back whether the checks pass or not: the baseline is INBOX's and
    // Archive's too, and a test that left it flagged would fail the *next* run, or another
    // suite, rather than the one that broke.
    clear_flag(&provider, &account, &baseline).await;
    let checked = AssertUnwindSafe(delta_reconciles(&provider, &account))
        .catch_unwind()
        .await;
    clear_flag(&provider, &account, &baseline).await;
    if let Err(failed) = checked {
        resume_unwind(failed);
    }
}

/// The baseline's key, from a sync into a throwaway store.
async fn baseline_key(provider: &Live, account: &AccountId) -> ProviderKey {
    let store = new_store();
    sync(provider, &store, account).await;
    by_subject(&rows_in(&store, account).await, BASELINE)
        .mail
        .key
        .clone()
}

async fn clear_flag(provider: &Live, account: &AccountId, key: &ProviderKey) {
    provider
        .edit_mail(account, &MailEdit::set_flagged(key.clone(), false))
        .await
        .expect("clear the baseline's flag");
}

fn new_store() -> Store {
    SqliteStore::open_in_memory(ManualClock::new("2026-06-08T00:00:00Z".parse().unwrap()))
        .expect("store")
}

async fn sync(provider: &Live, store: &Store, account: &AccountId) {
    sync_mail(
        core::slice::from_ref(provider),
        store,
        account,
        WorkerId::new("imap-live-qresync"),
        Duration::from_mins(5),
        StreamTuning::new(0, 0),
        &IgnoreCommits,
    )
    .await;
}

async fn delta_reconciles(provider: &Live, account: &AccountId) {
    let store = new_store();

    // ---- Snapshot sync: the three seeded copies and the plant land, and the cursor
    //      records the HIGHESTMODSEQ baseline (the QRESYNC SELECT carries it). ----
    sync(provider, &store, account).await;

    let before = rows_in(&store, account).await;
    assert_eq!(
        before.len(),
        4,
        "QResync holds its three seeded messages and this run's plant"
    );

    // Targets by harness-controlled subject (never by server UID).
    let to_flag = by_subject(&before, BASELINE);
    let to_delete = by_subject(&before, EXPUNGE_TARGET);
    assert!(
        !to_flag.mail.flags.flagged(),
        "the baseline starts unflagged"
    );
    let flagged_key = to_flag.mail.key.clone();
    let deleted_key = to_delete.mail.key.clone();

    // ---- Mutate on the server: flag one message, permanently expunge another. ----
    provider
        .edit_mail(account, &MailEdit::set_flagged(flagged_key.clone(), true))
        .await
        .expect("flag a message");
    provider
        .edit_mail(account, &MailEdit::delete(deleted_key.clone()))
        .await
        .expect("expunge a message");

    // ---- QRESYNC delta sync: reconciles BOTH changes incrementally. ----
    sync(provider, &store, account).await;

    let after = rows_in(&store, account).await;

    // The expunged plant is gone — a delta tombstone, which only QRESYNC's VANISHED can
    // deliver without a full re-snapshot.
    assert_eq!(
        after.len(),
        3,
        "the expunged message was tombstoned by the delta"
    );
    assert!(
        !after.iter().any(|r| r.mail.key == deleted_key),
        "the expunged message must not linger in the store"
    );
    // The seeded duplicates are untouched.
    for copy in [
        "Duplicate Message-ID (copy A)",
        "Duplicate Message-ID (copy B)",
    ] {
        by_subject(&after, copy);
    }
    // The baseline now carries \Flagged — the delta applied the flag change.
    let reflagged = after
        .iter()
        .find(|r| r.mail.key == flagged_key)
        .expect("the flagged message is still present");
    assert!(
        reflagged.mail.flags.flagged(),
        "the delta applied the server-side flag change"
    );
    assert!(
        reflagged
            .keywords
            .iter()
            .any(|k| k.as_system() == Some(SystemKeyword::Flagged)),
        "and the keyword membership moved with it"
    );
    // The delta reported state only, so the content it never sent is untouched.
    assert_eq!(
        reflagged.mail.subject.as_deref(),
        Some(BASELINE),
        "a flag change must not rewrite the message"
    );
}

// The self-signed harness cert is trusted via `engine_tls`'s test-only
// accept-any config (see `no_verify_connector`), so no local verifier lives here.
