//! A write behind an older one that waits is queued at once and made after it, whichever driver
//! asked for it. A send first gives up the waiting saves of its own draft.

use engine_core::mail::{LabelId, MessageMetadata};
use engine_provider::LabelChange;
use engine_store::PendingOpClaim;
use tokio::time::Instant;

use super::{
    queued_edits::{inbox_with_one, shown, sync},
    unknown_edit::{Silent, red, store_and_clock, target},
    *,
};
use crate::{
    DrainReport, MailEditSent, MailboxChange, SyncError, delete_draft_mail, edit_label,
    edit_mailbox, put_draft_mail, report_message,
};

const TTL: Duration = Duration::from_mins(1);

fn answering() -> Silent {
    let provider = Silent::default();
    provider.answers.store(true, Ordering::SeqCst);
    provider
}

fn offline(provider: &Silent, offline: bool) {
    provider.offline.store(offline, Ordering::SeqCst);
}

async fn edit(
    provider: &Silent,
    store: &SqliteStore<ManualClock>,
    id: &str,
    edit: &MailEdit,
) -> MailEditSent {
    edit_mail(provider, store, &account(), worker(), TTL, id, edit)
        .await
        .unwrap()
}

async fn drain(
    provider: &Silent,
    store: &SqliteStore<ManualClock>,
    clock: &ManualClock,
) -> DrainReport {
    clock.advance(Duration::from_hours(1));
    drain_outbox(provider, store, &account(), worker(), TTL)
        .await
        .unwrap()
}

/// Flagged offline, unflagged once back online: the second is queued behind the first, both go
/// out in that order, and the message ends as last asked for. So too where the process ends and
/// the store is opened again in between.
#[tokio::test(start_paused = true)]
async fn the_later_of_two_choices_stands_whatever_failed_in_between() {
    for restarts in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.db");
        let clock = clock();
        let mut store = SqliteStore::open(&path, clock.clone()).unwrap();
        sync(&inbox_with_one(), &store).await;
        let provider = answering();
        let edits = [true, false].map(|on| MailEdit::set_flagged(target(), on));
        offline(&provider, true);
        edit(&provider, &store, "flag", &edits[0]).await;
        offline(&provider, false);
        let started = Instant::now();
        let second = edit(&provider, &store, "unflag", &edits[1]).await;
        assert!(matches!(second, MailEditSent::Queued { .. }), "{second:?}");
        assert_eq!(started.elapsed(), Duration::ZERO, "nothing to wait for");
        assert_eq!(provider.made(), [""; 0]);
        assert_eq!(shown(&store).await, (false, false));

        if restarts {
            drop(store);
            store = SqliteStore::open(&path, clock.clone()).unwrap();
            store.recover_interrupted_ops().await.unwrap();
        }
        let report = drain(&provider, &store, &clock).await;
        assert_eq!((report.delivered(), report.deferred), (2, 0));
        assert_eq!(provider.made(), edits.map(|edit| format!("edit {edit:?}")));
        assert_eq!(shown(&store).await, (false, false));
    }
}

/// While the older one still fails, a drain counts the newer one as left alone.
#[tokio::test]
async fn a_drain_leaves_what_is_behind_a_failure_alone() {
    let (provider, (store, clock)) = (answering(), store_and_clock());
    offline(&provider, true);
    for on in [true, false] {
        edit(
            &provider,
            &store,
            &format!("{on}"),
            &MailEdit::set_flagged(target(), on),
        )
        .await;
    }
    let report = drain(&provider, &store, &clock).await;
    assert_eq!(
        (report.attempted.len(), report.deferred),
        (1, 1),
        "{report:?}"
    );
}

/// Every driver with no answer of its own for it says that the write is queued, and does not wait
/// for the older one; the next drain makes both.
#[tokio::test(start_paused = true)]
async fn every_driver_says_that_a_write_behind_another_is_queued() {
    let (provider, (store, clock)) = (answering(), store_and_clock());
    let (p, s, a) = (&provider, &store, &account());
    let folder = |name: &str| MailboxChange::Create {
        name: name.to_owned(),
        parent: None,
    };
    let recolour = |label: &str| LabelChange::Recolour {
        target: format!("category:{label}").parse::<LabelId>().unwrap(),
        colour: Some(red()),
    };
    let message = draft("compose@test.local");
    let junk = MailboxId::try_from("Junk").unwrap();
    let report = MessageReport::new(target(), ReportVerdict::Junk, junk);
    let nothing = MessageMetadata::default();

    offline(p, true);
    edit(p, s, "flag", &MailEdit::set_flagged(target(), true)).await;
    submit_mail(p, s, a, worker(), TTL, &message)
        .await
        .unwrap_err();
    edit_mailbox(p, s, a, worker(), TTL, "folder", &folder("One"))
        .await
        .unwrap_err();
    edit_label(p, s, a, worker(), TTL, "label", &recolour("Home"))
        .await
        .unwrap_err();

    offline(p, false);
    let started = Instant::now();
    let answers = [
        report_message(p, s, a, worker(), TTL, "report", &report)
            .await
            .err(),
        delete_draft_mail(p, s, a, worker(), TTL, &target())
            .await
            .err(),
        put_draft_mail(p, s, a, worker(), TTL, &message, None, &nothing)
            .await
            .err(),
        edit_mailbox(p, s, a, worker(), TTL, "folder-2", &folder("Two"))
            .await
            .err(),
        edit_label(p, s, a, worker(), TTL, "label-2", &recolour("Work"))
            .await
            .err(),
        submit_mail(p, s, a, worker(), TTL, &message).await.err(),
    ];
    assert_eq!(started.elapsed(), Duration::ZERO);
    for (n, answer) in answers.iter().enumerate() {
        let Some(SyncError::Queued { op }) = answer else {
            panic!("{n}: {answer:?}");
        };
        let state = store.pending_op_state(*op).await.unwrap();
        assert_eq!(state, Some(PendingOpState::Pending), "{n}");
    }
    assert_eq!(provider.made(), [""; 0]);

    let report = drain(&provider, &store, &clock).await;
    assert_eq!((report.delivered(), report.deferred), (9, 0), "{report:?}");
    assert_eq!(provider.made().len(), 9, "{:?}", provider.made());
}

/// Saved offline, then sent: the message goes once, and the save, whose words it has, never runs.
#[tokio::test(start_paused = true)]
async fn a_send_gives_up_the_waiting_save_of_its_draft() {
    let (store, clock) = store_and_clock();
    let message = draft("compose@test.local");
    let offline = Silent::default();
    offline.offline.store(true, Ordering::SeqCst);
    put_draft_mail(
        &offline,
        &store,
        &account(),
        worker(),
        TTL,
        &message,
        None,
        &MessageMetadata::default(),
    )
    .await
    .unwrap_err();
    let save = store.list_pending_ops(account()).await.unwrap()[0].id;

    let provider = FakeMail::new(vec![], vec![]);
    submit_mail(&provider, &store, &account(), worker(), TTL, &message)
        .await
        .unwrap();
    assert_eq!(
        store.pending_op_state(save).await.unwrap(),
        Some(PendingOpState::Cancelled)
    );
    clock.advance(Duration::from_hours(1));
    let report = drain_outbox(&provider, &store, &account(), worker(), TTL)
        .await
        .unwrap();
    assert!(report.is_idle(), "{report:?}");
}

/// The save is still on its way when the message is sent. Where it fails, the send gives it up and
/// goes; where it outlasts the wait, the send is queued, and goes once with a later drain.
#[tokio::test(start_paused = true)]
async fn a_send_behind_a_save_on_its_way_goes_once() {
    for fails_in_time in [true, false] {
        let (store, clock) = store_and_clock();
        let message = draft("compose@test.local");
        let payload = serde_json::to_value(crate::DraftPut {
            draft: message.clone(),
            replacing: None,
            metadata: MessageMetadata::default(),
        })
        .unwrap();
        let save = store
            .enqueue_pending_op(
                account(),
                PendingOp::new(
                    IdempotencyKey::new("save").unwrap(),
                    PendingOpKind::MailDraftPut,
                    ResourceKey::new("draft:compose@test.local").unwrap(),
                    payload,
                ),
            )
            .await
            .unwrap();
        let request = LeaseRequest::new(worker(), Duration::from_hours(1));
        let PendingOpClaim::Leased(saving) = store
            .claim_pending_op(account(), save, request)
            .await
            .unwrap()
        else {
            panic!("claimable");
        };
        let failed = PendingOutcome::Failed {
            class: engine_core::error::FailureClass::Retryable,
            retry_after: None,
        };

        let provider = FakeMail::new(vec![], vec![]);
        let acct = account();
        let sending = submit_mail(&provider, &store, &acct, worker(), TTL, &message);
        let failing = async {
            tokio::time::sleep(Duration::from_secs(if fails_in_time { 2 } else { 60 })).await;
            store.mark_pending_op(&saving.lease, failed).await.unwrap();
        };
        let (sent, ()) = tokio::join!(sending, failing);
        let sends_left = if fails_in_time {
            sent.unwrap();
            0
        } else {
            assert!(matches!(sent, Err(SyncError::Queued { .. })), "{sent:?}");
            1
        };
        clock.advance(Duration::from_hours(1));
        let report = drain_outbox(&provider, &store, &account(), worker(), TTL)
            .await
            .unwrap();
        let sends = (report.attempted.iter())
            .filter(|op| op.kind == PendingOpKind::MailSubmit)
            .count();
        assert_eq!(sends, sends_left, "{report:?}");
        assert_eq!(store.list_pending_ops(account()).await.unwrap(), []);
    }
}

/// A removal that waits does not take what its user has asked to keep since. Every other older
/// change is made, in its turn.
#[tokio::test]
async fn a_removal_that_waits_is_taken_back_by_a_later_change_that_keeps_the_thing() {
    let (provider, (store, clock)) = (answering(), store_and_clock());
    offline(&provider, true);
    let archive = MailboxId::try_from("Archive").unwrap();
    let (flag, moved) = (
        MailEdit::set_flagged(target(), true),
        MailEdit::move_to(target(), archive),
    );
    let removal = MailEdit::delete(target());
    for (id, change) in [("flag", &flag), ("remove", &removal), ("move", &moved)] {
        edit(&provider, &store, id, change).await;
    }
    // Asked for last, a removal stands.
    let other = MailEdit::delete(ProviderKey::new("m2").unwrap());
    edit(&provider, &store, "other", &other).await;

    offline(&provider, false);
    drain(&provider, &store, &clock).await;
    let made = [flag, moved, other].map(|edit| format!("edit {edit:?}"));
    assert_eq!(provider.made(), made);
    assert_eq!(store.list_pending_ops(account()).await.unwrap(), []);
}
