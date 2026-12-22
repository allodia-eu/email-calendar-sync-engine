//! A store file with attempted sends waiting in its outbox, as an engine at schema version 28
//! wrote it (`tests/fixtures/README.md`).
//!
//! That engine parked a send the same way after a server error, which the server may have sent
//! before, and after an attempt that reached nothing. The rows cannot be told apart, so none of
//! them may be sent without asking.

use core::time::Duration;
use std::path::{Path, PathBuf};

use engine_core::{
    error::FailureClass,
    ids::AccountId,
    write::{PendingOpId, PendingOutcome},
};
use engine_store::{
    ClaimRejection, Confirmation, LeaseRequest, ManualClock, OpRejection, PendingOpClaim,
    PendingOpState, Store, StoreRead, WorkerId,
};
use serde_json::Value;
use store_sqlite::SqliteStore;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

/// A copy of the file, opened a day after it was written, with its account and its three ops.
fn open(dir: &tempfile::TempDir) -> (SqliteStore<ManualClock>, AccountId, Vec<PendingOpId>) {
    let path = dir.path().join("store.db");
    std::fs::copy(fixture("queued_sends.db"), &path).expect("copy");
    let text = std::fs::read_to_string(fixture("queued_sends.json")).expect("manifest");
    let manifest: Value = serde_json::from_str(&text).expect("JSON");
    let account =
        AccountId::try_from(manifest["account"].as_str().expect("text")).expect("account id");
    let ops = manifest["operations"]
        .as_array()
        .expect("operations")
        .iter()
        .map(|op| serde_json::from_value(op["op"].clone()).expect("an op id"))
        .collect();
    let clock = ManualClock::new("2026-12-23T09:00:00Z".parse().expect("instant"));
    (SqliteStore::open(&path, clock).expect("open"), account, ops)
}

fn request() -> LeaseRequest {
    LeaseRequest::new(WorkerId::new("worker"), Duration::from_mins(5))
}

#[tokio::test]
async fn no_drain_takes_a_send_an_older_build_attempted() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (store, account, ops) = open(&dir);
    let claimed = store
        .claim_pending_ops(account.clone(), request(), 10)
        .await
        .expect("claim");
    assert!(claimed.is_empty(), "{claimed:?}");
    let rows = store.list_pending_ops(account).await.expect("outbox");
    assert_eq!(rows.iter().map(|row| row.id).collect::<Vec<_>>(), ops);
    for row in rows {
        assert_eq!(row.state, PendingOpState::NeedsConfirmation, "{row:?}");
        assert_eq!(row.attempts, 1, "holding a send is not an attempt");
        assert!(row.detail.is_some(), "{row:?}");
    }
}

/// The queue says so before anything has claimed: a read decides as a claim will.
#[tokio::test]
async fn the_outbox_shows_such_a_send_as_unconfirmed_from_the_start() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (store, account, ops) = open(&dir);
    let rows = store.list_pending_ops(account).await.expect("outbox");
    let states: Vec<_> = rows.iter().map(|row| row.state).collect();
    assert_eq!(states, [PendingOpState::NeedsConfirmation; 3]);
    let state = store.pending_op_state(ops[0]).await.expect("state");
    assert_eq!(state, Some(PendingOpState::NeedsConfirmation));
}

#[tokio::test]
async fn neither_a_claim_by_id_nor_a_hurry_sends_it() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (store, account, ops) = open(&dir);
    let claim = store
        .claim_pending_op(account.clone(), ops[0], request())
        .await
        .expect("claim");
    assert!(
        matches!(claim, PendingOpClaim::Refused(ClaimRejection::Settled)),
        "{claim:?}"
    );
    let hurried = store
        .retry_pending_op_now(account, ops[1])
        .await
        .expect("retry");
    assert_eq!(hurried, Some(OpRejection::AwaitingConfirmation));
}

/// The older build was sending it a second time when its process died, before the message was
/// handed over: that says nothing about the first attempt.
#[tokio::test]
async fn an_attempt_that_died_does_not_vouch_for_the_one_before_it() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (store, account, ops) = open(&dir);
    rusqlite::Connection::open(dir.path().join("store.db"))
        .expect("open")
        .execute(
            "UPDATE pending_op SET state = 'InFlight', lease_expiry = '2026-12-22T09:05:00Z'
              WHERE id = 1",
            [],
        )
        .expect("update");
    let claimed = store
        .claim_pending_ops(account, request(), 10)
        .await
        .expect("claim");
    assert!(claimed.is_empty(), "{claimed:?}");
    let state = store.pending_op_state(ops[0]).await.expect("state");
    assert_eq!(state, Some(PendingOpState::NeedsConfirmation));
}

/// Once the user says it did not arrive, it is sent, and a later failure that certainly sent
/// nothing does not ask again.
#[tokio::test]
async fn the_answer_that_it_did_not_arrive_sends_it() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (store, account, ops) = open(&dir);
    let refused = store
        .confirm_pending_op(account.clone(), ops[2], Confirmation::NotDelivered)
        .await
        .expect("confirm");
    assert_eq!(refused, None);
    for attempt in 0..2 {
        let claim = store
            .claim_pending_op(account.clone(), ops[2], request())
            .await
            .expect("claim");
        let PendingOpClaim::Leased(leased) = claim else {
            panic!("attempt {attempt}: {claim:?}");
        };
        let nothing_sent = PendingOutcome::Failed {
            class: FailureClass::Retryable,
            retry_after: Some(engine_core::time::Duration::ZERO),
        };
        store
            .mark_pending_op(&leased.lease, nothing_sent)
            .await
            .expect("mark");
    }
}

/// The older build called a failure a rate limit only where the server had refused the request, so
/// a send with one attempt behind it, ended by that, was never sent.
#[tokio::test]
async fn a_send_whose_one_attempt_was_throttled_goes_out() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (store, account, ops) = open(&dir);
    rusqlite::Connection::open(dir.path().join("store.db"))
        .expect("open")
        .execute_batch(
            "UPDATE pending_op SET failure_class = 'RateLimited';
             UPDATE pending_op SET attempts = 2 WHERE id = 2;",
        )
        .expect("update");
    let claimed = store
        .claim_pending_ops(account, request(), 10)
        .await
        .expect("claim");
    let claimed: Vec<PendingOpId> = claimed.iter().map(|op| op.id).collect();
    assert_eq!(claimed, [ops[0], ops[2]]);
}
