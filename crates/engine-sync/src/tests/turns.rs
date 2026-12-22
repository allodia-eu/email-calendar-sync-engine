//! Two waiting changes to one thing: which of them is made, and in what order, whether a drain
//! finds them or a driver asks for the second with the first still waiting.

use engine_core::mail::LabelId;
use engine_provider::LabelChange;
use engine_store::PendingOpClaim;

use super::{
    unknown_edit::{Silent, red, store_and_clock, target},
    *,
};
use crate::{DrainReport, MailEditSent, edit_label, mail_edit_op, queue_mail_edit, report_message};

const TTL: Duration = Duration::from_mins(1);

fn answering() -> Silent {
    let provider = Silent::default();
    provider.answers.store(true, Ordering::SeqCst);
    provider
}

fn folder(id: &str) -> MailboxId {
    MailboxId::try_from(id).unwrap()
}

fn to(destination: &str) -> MailEdit {
    MailEdit::move_from(target(), folder("Inbox"), folder(destination))
}

fn made(edits: &[&MailEdit]) -> Vec<String> {
    edits.iter().map(|edit| format!("edit {edit:?}")).collect()
}

async fn queue(store: &SqliteStore<ManualClock>, edits: &[&MailEdit]) {
    for (n, edit) in edits.iter().enumerate() {
        queue_mail_edit(store, &account(), &format!("edit-{n}"), edit)
            .await
            .unwrap();
    }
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

async fn nothing_left(store: &SqliteStore<ManualClock>) {
    assert_eq!(store.list_pending_ops(account()).await.unwrap(), []);
}

/// Moved twice while neither move could be made: the message goes where it was last moved. A move
/// out of the mailbox the first one goes to is a move of its own, and both are made.
#[tokio::test]
async fn the_later_of_two_waiting_moves_is_made_alone() {
    let (one, two) = (to("One"), to("Two"));
    let whole = MailEdit::move_to(target(), folder("Two"));
    let on = MailEdit::move_from(target(), folder("One"), folder("Two"));
    for (later, expected) in [
        (&two, vec![&two]),
        (&whole, vec![&whole]),
        (&on, vec![&one, &on]),
    ] {
        let (provider, (store, clock)) = (answering(), store_and_clock());
        queue(&store, &[&one, later]).await;
        drain(&provider, &store, &clock).await;
        assert_eq!(provider.made(), made(&expected));
        nothing_left(&store).await;
    }
}

/// The first move failed while offline; back online, the second is made at once, alone.
#[tokio::test(start_paused = true)]
async fn a_move_asked_for_again_goes_out_at_once() {
    let (provider, (store, clock)) = (answering(), store_and_clock());
    provider.offline.store(true, Ordering::SeqCst);
    let sent = async |id: &str, edit: &MailEdit| {
        edit_mail(&provider, &store, &account(), worker(), TTL, id, edit)
            .await
            .unwrap()
    };
    sent("one", &to("One")).await;
    provider.offline.store(false, Ordering::SeqCst);
    let second = sent("two", &to("Two")).await;
    assert!(matches!(second, MailEditSent::Applied(_)), "{second:?}");
    drain(&provider, &store, &clock).await;
    assert_eq!(provider.made(), made(&[&to("Two")]));
    nothing_left(&store).await;
}

/// "Junk", then "not junk": the message is not left in Junk, nor reported twice.
#[tokio::test(start_paused = true)]
async fn a_report_taken_back_while_it_waits_is_not_made() {
    let (provider, (store, clock)) = (answering(), store_and_clock());
    provider.offline.store(true, Ordering::SeqCst);
    for (id, verdict, destination) in [
        ("junk", ReportVerdict::Junk, "Junk"),
        ("not junk", ReportVerdict::NotJunk, "Inbox"),
    ] {
        let report = MessageReport::new(target(), verdict, folder(destination));
        report_message(&provider, &store, &account(), worker(), TTL, id, &report)
            .await
            .unwrap_err();
    }
    provider.offline.store(false, Ordering::SeqCst);
    drain(&provider, &store, &clock).await;
    assert_eq!(provider.made(), ["report"]);
    nothing_left(&store).await;
}

/// Moved, then read, both waiting: on a server whose move gives the message a new key, the keyword
/// could not be set after it.
#[tokio::test]
async fn a_keyword_is_changed_before_a_waiting_move() {
    let (provider, (store, clock)) = (answering(), store_and_clock());
    let (flag, moved) = (MailEdit::set_flagged(target(), true), to("One"));
    let (read, unflag) = (
        MailEdit::mark_seen(target(), true),
        MailEdit::set_flagged(target(), false),
    );
    queue(&store, &[&flag, &moved, &read, &unflag]).await;
    let report = drain(&provider, &store, &clock).await;
    assert_eq!(provider.made(), made(&[&flag, &read, &unflag, &moved]));
    assert_eq!((report.delivered(), report.deferred), (4, 0));
    nothing_left(&store).await;
}

/// The move waits for its retry: a keyword change asked for meanwhile is sent, not queued.
#[tokio::test(start_paused = true)]
async fn a_waiting_move_does_not_hold_a_keyword_back() {
    let (provider, (store, clock)) = (answering(), store_and_clock());
    provider.offline.store(true, Ordering::SeqCst);
    let sent = async |id: &str, edit: &MailEdit| {
        edit_mail(&provider, &store, &account(), worker(), TTL, id, edit)
            .await
            .unwrap()
    };
    let (moved, read) = (to("One"), MailEdit::mark_seen(target(), true));
    sent("move", &moved).await;
    provider.offline.store(false, Ordering::SeqCst);
    let second = sent("read", &read).await;
    assert!(matches!(second, MailEditSent::Applied(_)), "{second:?}");
    drain(&provider, &store, &clock).await;
    assert_eq!(provider.made(), made(&[&read, &moved]));
}

/// A keyword change that failed goes before the move all the same: made the other way round, it
/// would be lost. While it waits, so does the move.
#[tokio::test]
async fn a_move_waits_for_a_keyword_that_goes_before_it() {
    let (provider, (store, clock)) = (answering(), store_and_clock());
    let (moved, read) = (to("One"), MailEdit::mark_seen(target(), true));
    queue(&store, &[&moved, &read]).await;
    provider.offline.store(true, Ordering::SeqCst);
    let report = drain(&provider, &store, &clock).await;
    assert_eq!(
        (report.attempted.len(), report.deferred),
        (1, 1),
        "{report:?}"
    );
    provider.offline.store(false, Ordering::SeqCst);
    drain(&provider, &store, &clock).await;
    assert_eq!(provider.made(), made(&[&read, &moved]));
}

/// `edit` queued to wait on an op that was withdrawn, so it is never made.
async fn queue_stuck(store: &SqliteStore<ManualClock>, edit: &MailEdit) {
    let send = PendingOp::new(
        IdempotencyKey::new("send").unwrap(),
        PendingOpKind::MailSubmit,
        ResourceKey::new("send").unwrap(),
        serde_json::to_value(draft("held@test.local")).unwrap(),
    );
    let send = store.enqueue_pending_op(account(), send).await.unwrap();
    let mut op = mail_edit_op("stuck", edit).unwrap();
    op.depends_on.push(send);
    store.enqueue_pending_op(account(), op).await.unwrap();
    let lease = LeaseRequest::new(worker(), TTL);
    let claimed = store
        .claim_pending_op(account(), send, lease)
        .await
        .unwrap();
    let PendingOpClaim::Leased(leased) = claimed else {
        panic!("claimable");
    };
    let refused = PendingOutcome::Failed {
        class: FailureClass::Permanent,
        retry_after: None,
    };
    store.mark_pending_op(&leased.lease, refused).await.unwrap();
}

/// A keyword change that waits on something refused goes nowhere, and holds no move.
#[tokio::test]
async fn a_keyword_that_cannot_go_holds_no_move() {
    let (provider, (store, clock)) = (answering(), store_and_clock());
    queue_stuck(&store, &MailEdit::mark_seen(target(), true)).await;
    let moved = to("One");
    queue(&store, &[&moved]).await;
    drain(&provider, &store, &clock).await;
    assert_eq!(provider.made(), made(&[&moved]));
}

/// A keyword change that goes before a waiting move, and itself waits on a send further down the
/// queue: refused in the move's turn, it is made in its own, in the same pass.
#[tokio::test]
async fn an_op_refused_in_anothers_turn_still_gets_its_own() {
    let (provider, (store, clock)) = (answering(), store_and_clock());
    let (moved, read) = (to("One"), MailEdit::mark_seen(target(), true));
    queue(&store, &[&moved]).await;
    let send = PendingOp::new(
        IdempotencyKey::new("send").unwrap(),
        PendingOpKind::MailSubmit,
        ResourceKey::new("send").unwrap(),
        serde_json::to_value(draft("on-its-way@test.local")).unwrap(),
    );
    let send = store.enqueue_pending_op(account(), send).await.unwrap();
    let mut op = mail_edit_op("read", &read).unwrap();
    op.depends_on.push(send);
    store.enqueue_pending_op(account(), op).await.unwrap();

    let report = drain(&provider, &store, &clock).await;
    let [moved, read] = [&moved, &read].map(|edit| format!("edit {edit:?}"));
    assert_eq!(provider.made(), [moved, "send".to_owned(), read]);
    assert_eq!((report.delivered(), report.deferred), (3, 0), "{report:?}");
    nothing_left(&store).await;
}

/// A pass that only withdrew something changed the outbox, and says so.
#[tokio::test]
async fn a_pass_that_only_withdrew_something_is_not_idle() {
    let (provider, (store, clock)) = (answering(), store_and_clock());
    queue(&store, &[&MailEdit::delete(target())]).await;
    let first = store.list_pending_ops(account()).await.unwrap()[0].id;
    queue_stuck(&store, &to("One")).await;
    let report = drain(&provider, &store, &clock).await;
    assert_eq!(provider.made(), [""; 0]);
    assert!(!report.is_idle(), "{report:?}");
    let [gone] = &report.withdrawn[..] else {
        panic!("one op was withdrawn: {report:?}");
    };
    assert_eq!((gone.id, gone.kind), (first, PendingOpKind::MailEdit));
    assert!(gone.by > first);
    assert_eq!(
        store.pending_op_state(first).await.unwrap(),
        Some(PendingOpState::Cancelled)
    );
}

/// A rename that makes the label anew gives it another id, and the old one keeps no colour to
/// change: the colour asked for last is given first.
#[tokio::test]
async fn a_label_is_recoloured_before_a_waiting_rename() {
    let (provider, (store, clock)) = (answering(), store_and_clock());
    let label = || "category:Work".parse::<LabelId>().unwrap();
    let rename = LabelChange::Rename {
        target: label(),
        name: "Play".to_owned(),
    };
    let recolour = LabelChange::Recolour {
        target: label(),
        colour: Some(red()),
    };
    provider.offline.store(true, Ordering::SeqCst);
    for (id, change) in [("rename", &rename), ("recolour", &recolour)] {
        edit_label(&provider, &store, &account(), worker(), TTL, id, change)
            .await
            .unwrap_err();
    }
    provider.offline.store(false, Ordering::SeqCst);
    drain(&provider, &store, &clock).await;
    assert_eq!(
        provider.made(),
        [format!("label {recolour:?}"), format!("label {rename:?}")]
    );
    nothing_left(&store).await;
}
