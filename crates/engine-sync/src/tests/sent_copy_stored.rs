//! A send awaiting confirmation whose copy is already stored: the copy arrived while the send was
//! still in flight, and no later delta brings it again.

use engine_core::write::PendingOpId;
use engine_store::PendingOpClaim;

use super::{
    sent_copy::{SENT_UNDER, copy_in, mailboxes, sync},
    *,
};
use crate::{DrainOutcome, SyncError, refresh_folders};

const TTL: Duration = Duration::from_mins(5);

async fn send(
    provider: &FakeMail,
    store: &SqliteStore<ManualClock>,
) -> Result<crate::SubmitOutcome, SyncError> {
    submit_mail(
        provider,
        store,
        &account(),
        worker(),
        TTL,
        &draft(SENT_UNDER),
    )
    .await
}

async fn listed(store: &SqliteStore<ManualClock>) -> Vec<PendingOpState> {
    let rows = store.list_pending_ops(account()).await.unwrap();
    rows.into_iter().map(|row| row.state).collect()
}

/// The server filed the copy, a push brought it in, and only then was the answer lost: the send
/// is known to have gone, so nobody is asked.
#[tokio::test]
async fn a_copy_stored_before_the_answer_was_lost_confirms_the_send_at_once() {
    let store = SqliteStore::open_in_memory(clock()).unwrap();
    let provider =
        FakeMail::new(mailboxes(), vec![copy_in("m-sent", "sent")]).failing(Fault::AmbiguousSubmit);
    sync(&provider, &store, StreamTuning::new(0, 0)).await;

    let outcome = send(&provider, &store)
        .await
        .expect("its copy says it went");

    assert_eq!(outcome.email_key, key("m-sent"));
    assert!(outcome.sent_copy.is_filed());
    assert_eq!(
        store.pending_op_state(outcome.op).await.unwrap(),
        Some(PendingOpState::Succeeded)
    );
}

/// The same for a queued send the drainer attempts.
#[tokio::test]
async fn a_drained_send_is_confirmed_by_a_copy_already_stored() {
    let (store, clock) = drain::store_and_clock();
    let refusing = FakeMail::new(mailboxes(), vec![]).failing_sends(1);
    send(&refusing, &store).await.expect_err("queued");
    clock.advance(Duration::from_mins(5));
    let provider =
        FakeMail::new(mailboxes(), vec![copy_in("m-sent", "sent")]).failing(Fault::AmbiguousSubmit);
    sync(&provider, &store, StreamTuning::new(0, 0)).await;

    let report = drain_outbox(&provider, &store, &account(), worker(), TTL)
        .await
        .unwrap();

    assert_eq!(report.attempted[0].outcome, DrainOutcome::Succeeded);
    assert_eq!(report.attempted[0].provider_key, Some(key("m-sent")));
    assert_eq!(listed(&store).await, []);
}

/// A copy in Drafts, or another message in Sent, is no proof.
#[tokio::test]
async fn another_stored_message_confirms_nothing() {
    let store = SqliteStore::open_in_memory(clock()).unwrap();
    let provider = FakeMail::new(
        mailboxes(),
        vec![
            copy_in("m-draft", "drafts"),
            message("m-other", "sent", "Another"),
        ],
    )
    .failing(Fault::AmbiguousSubmit);
    sync(&provider, &store, StreamTuning::new(0, 0)).await;

    let err = send(&provider, &store).await.expect_err("nothing says so");

    assert!(matches!(err, SyncError::Provider(err) if err.requires_confirmation()));
    assert_eq!(listed(&store).await, [PendingOpState::NeedsConfirmation]);
}

/// A process that ended mid-send, with the copy stored while the send still read as in flight:
/// the next pass brings nothing new, and settles the send from what the store holds.
async fn dead_send_with_its_copy_stored(
    provider: &FakeMail,
) -> (SqliteStore<ManualClock>, PendingOpId) {
    let (store, clock) = drain::store_and_clock();
    let op = store
        .enqueue_pending_op(
            account(),
            PendingOp::new(
                IdempotencyKey::new(format!("submit:{SENT_UNDER}")).unwrap(),
                PendingOpKind::MailSubmit,
                ResourceKey::new(format!("draft:{SENT_UNDER}")).unwrap(),
                serde_json::to_value(draft(SENT_UNDER)).unwrap(),
            ),
        )
        .await
        .unwrap();
    let PendingOpClaim::Leased(leased) = store
        .claim_pending_op(account(), op, LeaseRequest::new(worker(), TTL))
        .await
        .unwrap()
    else {
        panic!("a fresh op is claimable");
    };
    store.record_hand_over(&leased.lease).await.unwrap();
    sync(provider, &store, StreamTuning::new(0, 0)).await;
    assert_eq!(
        store.pending_op_state(op).await.unwrap(),
        Some(PendingOpState::InFlight),
        "its own worker may still say what became of it"
    );
    clock.advance(TTL + Duration::from_secs(1));
    (store, op)
}

#[tokio::test]
async fn the_next_pass_confirms_a_send_whose_copy_it_does_not_bring_again() {
    let provider = FakeMail::new(mailboxes(), vec![copy_in("m-sent", "sent")]);
    let (store, op) = dead_send_with_its_copy_stored(&provider).await;

    sync(&provider, &store, StreamTuning::new(0, 0)).await;

    assert_eq!(
        store.pending_op_state(op).await.unwrap(),
        Some(PendingOpState::Succeeded)
    );
}

/// A targeted refresh is what a push runs, and may be the only pass for a while.
#[tokio::test]
async fn a_targeted_refresh_confirms_it_too() {
    let provider = FakeMail::new(mailboxes(), vec![copy_in("m-sent", "sent")]);
    let (store, op) = dead_send_with_its_copy_stored(&provider).await;

    let report = refresh_folders(
        core::slice::from_ref(&provider),
        &store,
        &account(),
        worker(),
        TTL,
        StreamTuning::new(0, 0),
        &IgnoreCommits,
    )
    .await;

    assert!(report.account_steps.is_ok());
    assert_eq!(
        store.pending_op_state(op).await.unwrap(),
        Some(PendingOpState::Succeeded)
    );
}
