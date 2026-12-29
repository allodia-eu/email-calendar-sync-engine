//! An op whose outcome nobody knows: a change is let go and never repeated, and shows until the
//! server says what it holds; a draft save is held, because its words may exist nowhere else.

use core::time::Duration;

use engine_core::{
    ids::{AccountId, ProviderKey},
    time::UtcDateTime,
    write::{PendingOpId, PendingOpKind, PendingOutcome},
};

use super::{
    super::{acct, lease_request, pending_op_of, pk},
    interrupted::claim,
    keyword_edits::{
        FLAGGED, SEEN, accepted, flag, passes_over, queue, server_reports, settle, shown, stored,
    },
};
use crate::{
    lease::{Clock, ManualClock},
    outbox::{ClaimRejection, Confirmation, OpRejection, PendingOpClaim, PendingOpState},
    read::StoreRead,
    store::Store,
};

pub(in crate::contract) fn unknown() -> PendingOutcome {
    PendingOutcome::NeedsConfirmation {
        detail: "the reply never came".to_owned(),
    }
}

/// Queues an op of `kind` whose first attempt ends with its outcome unknown.
async fn unanswered<S: Store>(
    store: &S,
    account: &AccountId,
    kind: PendingOpKind,
    name: &'static str,
) -> PendingOpId {
    let op = store
        .enqueue_pending_op(account.clone(), pending_op_of(kind, name, name))
        .await
        .unwrap();
    let lease = claim(store, account, op, "worker").await;
    store.mark_pending_op(&lease, unknown()).await.unwrap();
    op
}

/// No claim takes a change let go, however long it waits, and it is not listed as a failure or as
/// anything else to act on. It holds neither its resource nor the ops that waited on it.
pub(in crate::contract) async fn a_change_with_an_unknown_outcome_is_let_go<
    S: Store + StoreRead,
>(
    store: &S,
    clock: &ManualClock,
) {
    let account = acct("acct-let-go");
    let edit = store
        .enqueue_pending_op(
            account.clone(),
            pending_op_of(PendingOpKind::MailEdit, "edit", "mail:m1"),
        )
        .await
        .unwrap();
    let mut dependent = pending_op_of(PendingOpKind::MailEdit, "waits", "mail:m2");
    dependent.depends_on.push(edit);
    let waiting = store
        .enqueue_pending_op(account.clone(), dependent)
        .await
        .unwrap();
    let lease = claim(store, &account, edit, "worker").await;
    store.mark_pending_op(&lease, unknown()).await.unwrap();

    for op in [edit, waiting] {
        assert_eq!(
            store.pending_op_state(op).await.unwrap(),
            Some(PendingOpState::Cancelled)
        );
    }
    assert_eq!(store.list_pending_ops(account.clone()).await.unwrap(), []);
    clock.advance(Duration::from_hours(48));
    assert_eq!(
        store
            .claim_pending_op(account.clone(), edit, lease_request("next", 300))
            .await
            .unwrap(),
        PendingOpClaim::Refused(ClaimRejection::Settled)
    );
    assert_eq!(
        store.retry_pending_op_now(account.clone(), edit).await,
        Ok(Some(OpRejection::Settled))
    );

    let next = store
        .enqueue_pending_op(
            account.clone(),
            pending_op_of(PendingOpKind::MailEdit, "again", "mail:m1"),
        )
        .await
        .unwrap();
    claim(store, &account, next, "worker").await;
}

/// The words of a draft save may exist nowhere else, so it is held with them. Nothing repeats it
/// on its own; the host may have it saved again, or give it up.
pub(in crate::contract) async fn a_draft_save_with_an_unknown_outcome_is_held<
    S: Store + StoreRead,
>(
    store: &S,
    clock: &ManualClock,
) {
    let account = acct("acct-held-draft");
    let save = unanswered(store, &account, PendingOpKind::MailDraftPut, "save").await;
    clock.advance(Duration::from_hours(48));

    let listed = store.list_pending_ops(account.clone()).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].state, PendingOpState::NeedsConfirmation);
    assert_eq!(listed[0].detail.as_deref(), Some("the reply never came"));
    assert_eq!(
        store
            .claim_pending_op(account.clone(), save, lease_request("next", 300))
            .await
            .unwrap(),
        PendingOpClaim::Refused(ClaimRejection::Settled)
    );

    assert_eq!(
        store
            .confirm_pending_op(account.clone(), save, Confirmation::NotDelivered)
            .await,
        Ok(None)
    );
    let lease = claim(store, &account, save, "worker").await;
    store.mark_pending_op(&lease, unknown()).await.unwrap();
    assert_eq!(
        store.cancel_pending_op(account.clone(), save).await,
        Ok(None)
    );
    assert_eq!(store.list_pending_ops(account).await.unwrap(), []);
}

async fn let_go_flag<S: Store>(
    store: &S,
    clock: &ManualClock,
    account: &AccountId,
    key: &ProviderKey,
) -> (UtcDateTime, UtcDateTime) {
    stored(store, account, key, &[]).await;
    let before = clock.now();
    clock.advance(Duration::from_secs(5));
    let op = queue(store, account, "flag", flag(key, true)).await;
    settle(store, account, op, unknown()).await;
    clock.advance(Duration::from_secs(5));
    (before, clock.now())
}

/// A change let go stays shown until a pass that began after it: one that read before cannot know
/// it. What that pass reports is shown, whatever it is, and a pass with nothing to report for the
/// message says that the server never made the change.
pub(in crate::contract) async fn a_change_let_go_shows_until_the_server_says<
    S: Store + StoreRead,
>(
    store: &S,
    clock: &ManualClock,
) {
    let key = pk("m1");

    let account = acct("acct-let-go-reported");
    let (before, after) = let_go_flag(store, clock, &account, &key).await;
    assert_eq!(shown(store, &account).await, (false, true));
    server_reports(store, &account, &key, &[], Some(before)).await;
    assert_eq!(
        shown(store, &account).await,
        (false, true),
        "a pass that read before the change was sent says nothing about it"
    );
    // The server made the change, and another client took it back and read the message.
    server_reports(store, &account, &key, &[SEEN], Some(after)).await;
    assert_eq!(shown(store, &account).await, (true, false));

    let account = acct("acct-let-go-unreported");
    let (before, after) = let_go_flag(store, clock, &account, &key).await;
    passes_over(store, &account, before).await;
    assert_eq!(shown(store, &account).await, (false, true));
    passes_over(store, &account, after).await;
    assert_eq!(
        shown(store, &account).await,
        (false, false),
        "nothing changed on the server, so the change was never made"
    );

    // The server's word is the last one: nothing brings the change back.
    server_reports(store, &account, &key, &[FLAGGED, SEEN], Some(clock.now())).await;
    server_reports(store, &account, &key, &[SEEN], Some(clock.now())).await;
    assert_eq!(shown(store, &account).await, (true, false));
}

/// The same change made again, or its opposite, is a new op, and the later choice shows.
pub(in crate::contract) async fn a_change_let_go_never_covers_a_later_one<S: Store + StoreRead>(
    store: &S,
    clock: &ManualClock,
) {
    let account = acct("acct-let-go-later");
    let key = pk("m1");
    let (_, after) = let_go_flag(store, clock, &account, &key).await;

    let unflag = queue(store, &account, "unflag", flag(&key, false)).await;
    assert_eq!(shown(store, &account).await, (false, false));
    settle(store, &account, unflag, accepted(&key)).await;
    assert_eq!(
        shown(store, &account).await,
        (false, false),
        "the accepted change was made after the one let go"
    );
    server_reports(store, &account, &key, &[SEEN], Some(after)).await;
    assert_eq!(shown(store, &account).await, (true, false));
}
