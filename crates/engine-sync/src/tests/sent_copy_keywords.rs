//! A sent copy's keywords on an adapter that keeps them after the send: the send's answer does
//! not wait for the copy, and the outbox records the edit that tags it for the drainer.

use engine_core::mail::Keyword;
use engine_provider::SubmissionReceipt;
use engine_store::{Confirmation, PendingOpRow};

use super::*;
use crate::SubmitOutcome;

fn keyword() -> Keyword {
    Keyword::new("project-x").unwrap()
}

fn tagged(message_id: &str) -> Draft {
    draft(message_id).with_sent_copy_keyword(keyword())
}

async fn send(provider: &FakeMail, store: &SqliteStore<ManualClock>, id: &str) -> SubmitOutcome {
    submit_mail(
        provider,
        store,
        &account(),
        worker(),
        Duration::from_mins(1),
        &tagged(id),
    )
    .await
    .unwrap()
}

/// The ops still waiting, other than the send itself.
async fn follow_ups(store: &SqliteStore<ManualClock>) -> Vec<PendingOpRow> {
    store
        .list_pending_ops(account())
        .await
        .unwrap()
        .into_iter()
        .filter(|row| row.kind == Some(PendingOpKind::MailEdit))
        .collect()
}

#[tokio::test]
async fn a_send_records_the_edit_that_keeps_its_keywords_and_reports_none_kept() {
    let provider = FakeMail::new(vec![], vec![]).keeping_keywords_after_the_send();
    let (store, _) = drain::store_and_clock();

    let outcome = send(&provider, &store, "tag-1@test.local").await;

    assert!(
        outcome.sent_copy_kept.keywords.is_empty(),
        "nothing reads as kept before the edit lands"
    );
    let queued = follow_ups(&store).await;
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].state, PendingOpState::Pending);
    let edit: MailEdit = serde_json::from_value(queued[0].payload.clone()).unwrap();
    assert_eq!(
        edit,
        MailEdit::SetKeywords {
            target: outcome.email_key.clone(),
            add: [keyword()].into(),
            remove: BTreeSet::new(),
        }
    );
}

#[tokio::test]
async fn an_adapter_that_keeps_them_within_the_send_records_no_edit() {
    let provider = FakeMail::new(vec![], vec![]);
    let (store, _) = drain::store_and_clock();

    send(&provider, &store, "tag-2@test.local").await;

    assert_eq!(
        follow_ups(&store).await,
        [] as [engine_store::PendingOpRow; 0]
    );
}

#[tokio::test]
async fn a_draft_asking_for_no_keyword_records_no_edit() {
    let provider = FakeMail::new(vec![], vec![]).keeping_keywords_after_the_send();
    let (store, _) = drain::store_and_clock();

    submit_mail(
        &provider,
        &store,
        &account(),
        worker(),
        Duration::from_mins(1),
        &draft("tag-3@test.local"),
    )
    .await
    .unwrap();

    assert_eq!(
        follow_ups(&store).await,
        [] as [engine_store::PendingOpRow; 0]
    );
}

#[tokio::test]
async fn the_drainer_applies_the_recorded_edit() {
    let provider = FakeMail::new(vec![], vec![]).keeping_keywords_after_the_send();
    let (store, _) = drain::store_and_clock();
    send(&provider, &store, "tag-4@test.local").await;

    let report = drain_outbox(
        &provider,
        &store,
        &account(),
        worker(),
        Duration::from_mins(1),
    )
    .await
    .unwrap();

    assert_eq!(report.attempted.len(), 1);
    assert_eq!(report.attempted[0].outcome, DrainOutcome::Succeeded);
    assert!(
        follow_ups(&store).await.is_empty(),
        "nothing is left waiting"
    );
}

/// A send the drainer delivers later keeps them too: the queued path is the one an offline send
/// takes, and it must not lose the keywords the inline path keeps.
#[tokio::test]
async fn a_queued_send_delivered_by_the_drainer_keeps_them_too() {
    let provider = FakeMail::new(vec![], vec![])
        .keeping_keywords_after_the_send()
        .failing_sends(1);
    let (store, clock) = drain::store_and_clock();
    refused(&provider, &store, "tag-5@test.local").await;
    clock.advance(Duration::from_mins(1));

    drain(&provider, &store).await;

    assert_eq!(edits(&provider), [tag("tag-5@test.local")]);
    assert_eq!(follow_ups(&store).await, []);
}

async fn refused(provider: &FakeMail, store: &SqliteStore<ManualClock>, id: &str) {
    submit_mail(provider, store, &account(), worker(), TTL, &tagged(id))
        .await
        .expect_err("no answer says it was delivered");
}

const TTL: Duration = Duration::from_mins(1);

async fn drain(provider: &FakeMail, store: &SqliteStore<ManualClock>) {
    drain_outbox(provider, store, &account(), worker(), TTL)
        .await
        .unwrap();
}

fn tag(message_id: &str) -> MailEdit {
    MailEdit::SetKeywords {
        target: SubmissionReceipt::placeholder_key(&MessageIdHeader::new(message_id).unwrap()),
        add: [keyword()].into(),
        remove: BTreeSet::new(),
    }
}

fn edits(provider: &FakeMail) -> Vec<MailEdit> {
    provider.edits.lock().unwrap().clone()
}

/// Nobody knows whether the message went, so nothing is tagged until that is settled; the
/// keywords then land on the copy, whoever settled it.
#[tokio::test]
async fn a_send_confirmed_by_the_host_keeps_its_keywords() {
    let provider = FakeMail::new(vec![], vec![])
        .keeping_keywords_after_the_send()
        .failing(Fault::AmbiguousSubmit);
    let (store, _) = drain::store_and_clock();
    refused(&provider, &store, "tag-6@test.local").await;
    drain(&provider, &store).await;
    assert_eq!(edits(&provider), [], "the send is not settled");

    let op = parked(&store).await;
    let refusal = store
        .confirm_pending_op(account(), op, Confirmation::Delivered)
        .await
        .unwrap();
    assert_eq!(refusal, None);
    drain(&provider, &store).await;

    assert_eq!(edits(&provider), [tag("tag-6@test.local")]);
}

#[tokio::test]
async fn a_send_confirmed_by_its_copy_keeps_its_keywords() {
    let provider = FakeMail::new(sent_copy::mailboxes(), vec![])
        .keeping_keywords_after_the_send()
        .failing(Fault::AmbiguousSubmit);
    let (store, _) = drain::store_and_clock();
    sent_copy::sync(&provider, &store, StreamTuning::new(0, 0)).await;
    refused(&provider, &store, sent_copy::SENT_UNDER).await;

    *provider.delta.lock().unwrap() = vec![sent_copy::copy_in("m-sent", "sent")];
    sent_copy::sync(&provider, &store, StreamTuning::new(0, 0)).await;
    drain(&provider, &store).await;

    assert_eq!(edits(&provider), [tag(sent_copy::SENT_UNDER)]);
}

/// A process that ended after the message was handed over settles its send the same way.
#[tokio::test]
async fn a_send_whose_process_ended_keeps_its_keywords() {
    let provider = FakeMail::new(vec![], vec![])
        .keeping_keywords_after_the_send()
        .failing(Fault::HangingSubmit);
    let (store, _) = drain::store_and_clock();
    let (account_id, tagged) = (account(), tagged("tag-7@test.local"));
    let send = submit_mail(&provider, &store, &account_id, worker(), TTL, &tagged);
    let cut_off = tokio::time::timeout(Duration::from_millis(50), send).await;
    assert!(cut_off.is_err(), "the attempt was dropped mid-send");
    store.recover_interrupted_ops().await.unwrap();

    let op = parked(&store).await;
    store
        .confirm_pending_op(account(), op, Confirmation::Delivered)
        .await
        .unwrap();
    let after = FakeMail::new(vec![], vec![]).keeping_keywords_after_the_send();
    drain(&after, &store).await;

    assert_eq!(edits(&after), [tag("tag-7@test.local")]);
}

/// The send that awaits confirmation.
async fn parked(store: &SqliteStore<ManualClock>) -> engine_core::write::PendingOpId {
    let rows = store.list_pending_ops(account()).await.unwrap();
    rows.into_iter()
        .find(|row| row.state == PendingOpState::NeedsConfirmation)
        .expect("a send awaits confirmation")
        .id
}

/// Withdrawing a message that did not go takes the keywords for its copy with it.
#[tokio::test]
async fn a_withdrawn_send_leaves_no_keywords_waiting() {
    let provider = FakeMail::new(vec![], vec![])
        .keeping_keywords_after_the_send()
        .failing(Fault::AmbiguousSubmit);
    let (store, _) = drain::store_and_clock();
    refused(&provider, &store, "tag-8@test.local").await;
    let op = parked(&store).await;
    store
        .confirm_pending_op(account(), op, Confirmation::NotDelivered)
        .await
        .unwrap();

    let refusal = store.cancel_pending_op(account(), op).await.unwrap();

    assert_eq!(refusal, None);
    assert_eq!(store.list_pending_ops(account()).await.unwrap(), []);
}

/// A send refused for good waits for its user, and the keywords for its copy wait for the send:
/// neither is work a later pass will find.
#[tokio::test]
async fn a_send_refused_for_good_leaves_no_work_to_defer() {
    let provider = FakeMail::new(vec![], vec![])
        .keeping_keywords_after_the_send()
        .failing(Fault::PermanentSubmit);
    let (store, _) = drain::store_and_clock();
    refused(&provider, &store, "tag-9@test.local").await;
    let rows = store.list_pending_ops(account()).await.unwrap();
    let states: Vec<PendingOpState> = rows.iter().map(|row| row.state).collect();
    assert_eq!(states, [PendingOpState::Failed, PendingOpState::Pending]);

    let report = drain_outbox(&provider, &store, &account(), worker(), TTL)
        .await
        .unwrap();

    assert!(report.is_idle());
    assert_eq!(report.deferred, 0);
}
