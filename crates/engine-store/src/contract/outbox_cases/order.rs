//! Ops on one resource run in the order they were queued. One that waits holds a newer one back,
//! unless only someone's decision could still make it run: then nothing would ever free the
//! resource.

use core::time::Duration;

use engine_core::{
    error::FailureClass,
    ids::AccountId,
    write::{PendingOpId, PendingOpKind, ResourceKey},
};

use super::{
    super::{acct, lease_request, pending_op_of, pk},
    interrupted::claim,
    keyword_edits::{accepted, flag, queue, refused, settle, shown, stored},
    let_go::unknown,
};
use crate::{
    lease::ManualClock,
    outbox::{ClaimRejection, Confirmation, MAX_ATTEMPTS, PendingOpClaim, PendingOpState},
    read::StoreRead,
    store::Store,
};

/// Queues an op of `kind` on `resource`, to run once `after` has succeeded.
async fn enqueue<S: Store>(
    store: &S,
    account: &AccountId,
    kind: PendingOpKind,
    (name, resource): (&str, &str),
    after: Option<PendingOpId>,
) -> PendingOpId {
    let mut op = pending_op_of(kind, name, resource);
    op.depends_on.extend(after);
    store.enqueue_pending_op(account.clone(), op).await.unwrap()
}

/// What a batch claim takes. Its leases are left to lapse.
async fn batch<S: Store>(store: &S, account: &AccountId) -> Vec<PendingOpId> {
    let leased = store
        .claim_pending_ops(account.clone(), lease_request("batch", 1), 10)
        .await
        .unwrap();
    leased.iter().map(|leased| leased.id).collect()
}

async fn held_back<S: Store>(store: &S, account: &AccountId, op: PendingOpId, why: &str) {
    assert_eq!(
        store
            .claim_pending_op(account.clone(), op, lease_request("driver", 300))
            .await
            .unwrap(),
        PendingOpClaim::Refused(ClaimRejection::Behind),
        "{why}"
    );
}

/// The older op waits out a backoff, then its turn: no claim takes the newer one meanwhile, and one
/// on another resource is not concerned.
pub(in crate::contract) async fn a_waiting_op_goes_before_a_newer_one<S: Store + StoreRead>(
    store: &S,
    clock: &ManualClock,
) {
    use PendingOpKind::{
        MailDraftPut, MailEdit, MailLabelEdit, MailReport, MailSubmit, MailboxEdit,
    };
    for (name, older, newer) in [
        ("acct-order-edits", MailEdit, MailEdit),
        ("acct-order-report", MailEdit, MailReport),
        ("acct-order-folders", MailboxEdit, MailboxEdit),
        ("acct-order-labels", MailLabelEdit, MailLabelEdit),
        ("acct-order-draft", MailDraftPut, MailSubmit),
        ("acct-order-send", MailSubmit, MailDraftPut),
    ] {
        let account = acct(name);
        let older = enqueue(store, &account, older, ("older", "one"), None).await;
        settle(store, &account, older, refused(FailureClass::Retryable)).await;
        let newer = enqueue(store, &account, newer, ("newer", "one"), None).await;
        held_back(store, &account, newer, name).await;
        let other = enqueue(store, &account, MailEdit, ("other", "two"), None).await;
        assert_eq!(batch(store, &account).await, [other], "{name}");

        clock.advance(Duration::from_hours(1));
        held_back(store, &account, newer, name).await;
        assert_eq!(batch(store, &account).await, [older, other], "{name}");
        clock.advance(Duration::from_hours(1));
        settle(store, &account, older, accepted(&pk("m1"))).await;
        claim(store, &account, newer, "driver").await;
    }
}

/// Claimed in the turn of an older op, an op is not held back by that one nor by any queued after
/// it, and still by one queued before it, by one on its way, and by a wait of its own.
pub(in crate::contract) async fn an_op_can_take_the_turn_of_an_older_one<S: Store + StoreRead>(
    store: &S,
    clock: &ManualClock,
) {
    let account = acct("acct-order-turn");
    let mut ops = Vec::new();
    for name in ["first", "older", "between", "newer"] {
        let kind = PendingOpKind::MailEdit;
        ops.push(enqueue(store, &account, kind, (name, "one"), None).await);
    }
    let newer = ops[3];
    let take = async |op: PendingOpId, turn: PendingOpId| {
        let lease = lease_request("driver", 300).in_turn_of(Some(turn));
        store
            .claim_pending_op(account.clone(), op, lease)
            .await
            .unwrap()
    };
    let behind = PendingOpClaim::Refused(ClaimRejection::Behind);
    assert_eq!(take(newer, ops[1]).await, behind, "the first goes first");
    assert_eq!(take(newer, newer).await, behind, "its own turn");
    let first = claim(store, &account, ops[0], "driver").await;
    let busy = PendingOpClaim::Refused(ClaimRejection::Busy);
    assert_eq!(take(newer, ops[1]).await, busy, "the first is on its way");
    store
        .mark_pending_op(&first, accepted(&pk("m1")))
        .await
        .unwrap();

    // A turn after the op's own is no turn to take.
    assert_eq!(take(ops[2], newer).await, behind);
    let PendingOpClaim::Leased(leased) = take(newer, ops[1]).await else {
        panic!("the turn of the older one is free");
    };
    store
        .mark_pending_op(&leased.lease, refused(FailureClass::Retryable))
        .await
        .unwrap();
    let backoff = PendingOpClaim::Refused(ClaimRejection::Backoff);
    assert_eq!(take(newer, ops[1]).await, backoff);
    clock.advance(Duration::from_hours(1));
    assert_eq!(
        batch(store, &account).await,
        [ops[1]],
        "the order is as it was"
    );
}

/// The waiting ops of one resource: not another's, another account's, or one that is on its way,
/// held or settled.
pub(in crate::contract) async fn the_waiting_ops_of_a_resource_are_listed<S: Store + StoreRead>(
    store: &S,
    clock: &ManualClock,
) {
    use PendingOpKind::{MailDraftPut, MailEdit};
    let (account, other) = (acct("acct-waiting"), acct("acct-waiting-other"));
    let listed = async |resource: &str| {
        let resource = ResourceKey::new(resource).unwrap();
        let rows = store
            .list_waiting_ops(account.clone(), &resource)
            .await
            .unwrap();
        let all = store.list_pending_ops(account.clone()).await.unwrap();
        for row in &rows {
            assert!(all.contains(row), "as the whole queue has it: {row:?}");
        }
        rows.iter().map(|row| row.id).collect::<Vec<_>>()
    };
    let held = enqueue(store, &account, MailDraftPut, ("held", "one"), None).await;
    settle(store, &account, held, unknown()).await;
    let done = enqueue(store, &account, MailEdit, ("done", "one"), None).await;
    settle(store, &account, done, accepted(&pk("m1"))).await;
    let first = enqueue(store, &account, MailEdit, ("first", "one"), None).await;
    enqueue(store, &account, MailEdit, ("elsewhere", "two"), None).await;
    enqueue(store, &other, MailEdit, ("other", "one"), None).await;
    let second = enqueue(store, &account, MailEdit, ("second", "one"), None).await;
    assert_eq!(listed("one").await, [first, second]);
    assert_eq!(listed("three").await, []);

    settle(store, &account, first, refused(FailureClass::Retryable)).await;
    assert_eq!(
        listed("one").await,
        [first, second],
        "it waits to be retried"
    );
    clock.advance(Duration::from_hours(1));
    claim(store, &account, first, "driver").await;
    assert_eq!(listed("one").await, [second]);
    clock.advance(Duration::from_hours(1));
    assert_eq!(listed("one").await, [first, second], "its worker is gone");
}

/// A flag waits and is taken off again: both are made, in that order, and the later one shows
/// throughout.
pub(in crate::contract) async fn the_later_of_two_waiting_choices_stands<S: Store + StoreRead>(
    store: &S,
    clock: &ManualClock,
) {
    let (account, key) = (acct("acct-order-opposite"), pk("m1"));
    stored(store, &account, &key, &[]).await;
    let on = queue(store, &account, "flag", flag(&key, true)).await;
    settle(store, &account, on, refused(FailureClass::Retryable)).await;
    let off = queue(store, &account, "unflag", flag(&key, false)).await;
    clock.advance(Duration::from_hours(1));
    for op in [on, off] {
        assert_eq!(shown(store, &account).await, (false, false));
        settle(store, &account, op, accepted(&key)).await;
    }
    assert_eq!(shown(store, &account).await, (false, false));
}

/// An op that fails for the last time it may be tried frees its resource, whatever else is queued
/// for the account's whole folder tree or label list.
pub(in crate::contract) async fn an_op_out_of_attempts_holds_nothing<S: Store + StoreRead>(
    store: &S,
    clock: &ManualClock,
) {
    for (name, kind) in [
        ("acct-spent-folders", PendingOpKind::MailboxEdit),
        ("acct-spent-labels", PendingOpKind::MailLabelEdit),
    ] {
        let account = acct(name);
        let stuck = enqueue(store, &account, kind, ("stuck", "all"), None).await;
        let next = enqueue(store, &account, kind, ("next", "all"), None).await;
        for _ in 0..MAX_ATTEMPTS {
            held_back(store, &account, next, name).await;
            settle(store, &account, stuck, refused(FailureClass::Retryable)).await;
            clock.advance(Duration::from_hours(1));
        }
        assert_eq!(
            store.pending_op_state(stuck).await.unwrap(),
            Some(PendingOpState::Failed)
        );
        assert_eq!(batch(store, &account).await, [next], "{name}");
    }

    // So does one its user withdraws.
    let account = acct("acct-order-withdrawn");
    let older = enqueue(
        store,
        &account,
        PendingOpKind::MailEdit,
        ("older", "one"),
        None,
    )
    .await;
    let newer = enqueue(
        store,
        &account,
        PendingOpKind::MailEdit,
        ("newer", "one"),
        None,
    )
    .await;
    held_back(store, &account, newer, "withdrawn").await;
    let refusal = store.cancel_pending_op(account.clone(), older).await;
    assert_eq!(refusal, Ok(None));
    claim(store, &account, newer, "driver").await;
}

/// The ways an op can wait for something no claim brings about.
#[derive(Debug, Clone, Copy)]
enum Stuck {
    /// A draft save nobody knows the outcome of.
    Held,
    /// On an op the server refused for good.
    OnRefused,
    /// On a send nobody knows the outcome of.
    OnHeld,
    /// On an op that waits on one refused for good.
    OnOneOnRefused,
    /// On an op the account does not have.
    OnUnknown,
    /// An op of a kind that no drain runs, after a failure.
    HostsOwn(PendingOpKind),
}

/// Queues the op that is stuck, on `one`.
async fn stuck<S: Store>(store: &S, account: &AccountId, how: Stuck) -> PendingOpId {
    use PendingOpKind::{MailDraftPut, MailEdit, MailSubmit};
    let one = ("stuck", "one");
    match how {
        Stuck::Held => {
            let op = enqueue(store, account, MailDraftPut, one, None).await;
            settle(store, account, op, unknown()).await;
            op
        }
        Stuck::OnRefused | Stuck::OnOneOnRefused => {
            let first = enqueue(store, account, MailEdit, ("first", "a"), None).await;
            let between = enqueue(store, account, MailEdit, ("between", "b"), Some(first)).await;
            settle(store, account, first, refused(FailureClass::Permanent)).await;
            let on = if matches!(how, Stuck::OnRefused) {
                first
            } else {
                between
            };
            enqueue(store, account, MailEdit, one, Some(on)).await
        }
        Stuck::OnHeld => {
            let send = enqueue(store, account, MailSubmit, ("send", "a"), None).await;
            settle(store, account, send, unknown()).await;
            enqueue(store, account, MailEdit, one, Some(send)).await
        }
        Stuck::OnUnknown => {
            enqueue(store, account, MailEdit, one, Some(PendingOpId::new(8_888))).await
        }
        Stuck::HostsOwn(kind) => {
            let op = enqueue(store, account, kind, one, None).await;
            settle(store, account, op, refused(FailureClass::Retryable)).await;
            op
        }
    }
}

/// None of them holds a newer op back, or the resource would be held for ever.
pub(in crate::contract) async fn an_op_that_cannot_run_holds_nothing<S: Store + StoreRead>(
    store: &S,
    _clock: &ManualClock,
) {
    for (n, how) in [
        Stuck::Held,
        Stuck::OnRefused,
        Stuck::OnHeld,
        Stuck::OnOneOnRefused,
        Stuck::OnUnknown,
        Stuck::HostsOwn(PendingOpKind::CalendarPatch),
        Stuck::HostsOwn(PendingOpKind::ContactPatch),
    ]
    .into_iter()
    .enumerate()
    {
        let (one, many) = (
            acct(&format!("acct-stuck-one-{n}")),
            acct(&format!("acct-stuck-all-{n}")),
        );
        for account in [&one, &many] {
            stuck(store, account, how).await;
        }
        let edit = PendingOpKind::MailEdit;
        let newer = enqueue(store, &one, edit, ("newer", "one"), None).await;
        claim(store, &one, newer, "driver").await;
        let newer = enqueue(store, &many, edit, ("newer", "one"), None).await;
        assert_eq!(batch(store, &many).await, [newer], "{how:?}");
    }
}

/// An op that waits for another that can still run holds its place, and one that could not run
/// holds it again once it can: the host says its held send was delivered.
pub(in crate::contract) async fn an_op_that_may_run_yet_holds_its_place<S: Store + StoreRead>(
    store: &S,
    _clock: &ManualClock,
) {
    use PendingOpKind::{MailEdit, MailSubmit};
    let account = acct("acct-order-chain");
    let first = enqueue(store, &account, MailEdit, ("first", "a"), None).await;
    let older = enqueue(store, &account, MailEdit, ("older", "one"), Some(first)).await;
    let newer = enqueue(store, &account, MailEdit, ("newer", "one"), None).await;
    held_back(store, &account, newer, "the first waits").await;
    let lease = claim(store, &account, first, "driver").await;
    held_back(store, &account, newer, "the first runs").await;
    assert_eq!(batch(store, &account).await, []);
    store
        .mark_pending_op(&lease, accepted(&pk("m1")))
        .await
        .unwrap();
    held_back(store, &account, newer, "the first is done").await;
    settle(store, &account, older, accepted(&pk("m1"))).await;
    claim(store, &account, newer, "driver").await;

    let account = acct("acct-order-confirmed");
    let send = enqueue(store, &account, MailSubmit, ("send", "a"), None).await;
    settle(store, &account, send, unknown()).await;
    enqueue(store, &account, MailEdit, ("older", "one"), Some(send)).await;
    let newer = enqueue(store, &account, MailEdit, ("newer", "one"), None).await;
    let refusal = store
        .confirm_pending_op(account.clone(), send, Confirmation::Delivered)
        .await;
    assert_eq!(refusal, Ok(None));
    held_back(store, &account, newer, "the send was delivered").await;
}
