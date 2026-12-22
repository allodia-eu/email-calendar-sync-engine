//! Enqueue, claim and mark: the outbox state machine's base cases.

use core::time::Duration;

use engine_core::{
    error::FailureClass,
    write::{PendingOpId, PendingOutcome},
};

use super::super::{acct, lease_request, pending_op, pk};
use crate::{
    error::StoreError,
    lease::{FenceToken, ManualClock, OpLease, WorkerId},
    outbox::PendingOpState,
    read::StoreRead,
    store::Store,
};

/// re-claimed; the new lease succeeds.
pub(in crate::contract) async fn expired_op_lease_is_rejected<S: Store + StoreRead>(
    store: &S,
    clock: &ManualClock,
) {
    let account = acct("acct-op-expiry");
    let op_id = store
        .enqueue_pending_op(account.clone(), pending_op("send-1", "draft-1"))
        .await
        .unwrap();

    let claimed_old = store
        .claim_pending_ops(account.clone(), lease_request("worker-old", 30), 10)
        .await
        .unwrap();
    assert_eq!(claimed_old.len(), 1);
    let old_lease = claimed_old[0].lease.clone();

    clock.advance(Duration::from_secs(90)); // the op lease expires
    // The claim recovers the dead attempt first: an interrupted edit is a retryable failure,
    // so it backs off before it runs again.
    let backing_off = store
        .claim_pending_ops(account.clone(), lease_request("worker-new", 30), 10)
        .await
        .unwrap();
    assert_eq!(backing_off, []);
    clock.advance(crate::retry_delay(1, None));
    let claimed_new = store
        .claim_pending_ops(account.clone(), lease_request("worker-new", 30), 10)
        .await
        .unwrap();
    assert_eq!(claimed_new.len(), 1);
    let new_lease = claimed_new[0].lease.clone();
    assert_ne!(old_lease.token(), new_lease.token());

    let rejected = store
        .mark_pending_op(
            &old_lease,
            PendingOutcome::Succeeded {
                provider_key: pk("server-1"),
            },
        )
        .await
        .expect_err("stale op lease must be rejected");
    assert_eq!(rejected, StoreError::StaleLease);

    store
        .mark_pending_op(
            &new_lease,
            PendingOutcome::Succeeded {
                provider_key: pk("server-1"),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        store.pending_op_state(op_id).await.unwrap(),
        Some(PendingOpState::Succeeded)
    );
}

/// `claim_pending_ops` never returns an op with unmet `depends_on`, nor two ops
/// sharing a `resource_key`.
pub(in crate::contract) async fn claim_filters_dependencies_and_resources<S: Store + StoreRead>(
    store: &S,
    _clock: &ManualClock,
) {
    let account = acct("acct-claim");
    let first_id = store
        .enqueue_pending_op(account.clone(), pending_op("first", "resource-x"))
        .await
        .unwrap();
    let mut dependent = pending_op("second", "resource-y");
    dependent.depends_on.push(first_id);
    let second_id = store
        .enqueue_pending_op(account.clone(), dependent)
        .await
        .unwrap();
    let third_id = store
        .enqueue_pending_op(account.clone(), pending_op("third", "resource-x"))
        .await
        .unwrap();

    // Only the first op runs: the second's dependency is unmet, the third
    // collides on `resource-x`.
    let round_one = store
        .claim_pending_ops(account.clone(), lease_request("worker", 30), 10)
        .await
        .unwrap();
    assert_eq!(
        round_one.iter().map(|l| l.id).collect::<Vec<_>>(),
        vec![first_id]
    );

    // While the first op holds `resource-x` in flight, a second claim returns
    // nothing: the third op is blocked by the busy resource, the second by its
    // still-unmet dependency.
    let blocked = store
        .claim_pending_ops(account.clone(), lease_request("worker", 30), 10)
        .await
        .unwrap();
    assert_eq!(blocked, []);

    store
        .mark_pending_op(
            &round_one[0].lease,
            PendingOutcome::Succeeded {
                provider_key: pk("server"),
            },
        )
        .await
        .unwrap();

    // Now the second (dependency satisfied) and third (resource free) both run.
    let round_two = store
        .claim_pending_ops(account.clone(), lease_request("worker", 30), 10)
        .await
        .unwrap();
    let mut got: Vec<PendingOpId> = round_two.iter().map(|l| l.id).collect();
    got.sort();
    let mut want = vec![second_id, third_id];
    want.sort();
    assert_eq!(got, want);
}

/// Re-enqueuing a duplicate idempotency key returns the original id and creates
/// no second op.
pub(in crate::contract) async fn enqueue_is_idempotent<S: Store + StoreRead>(
    store: &S,
    _clock: &ManualClock,
) {
    let account = acct("acct-idempotent");
    let first = store
        .enqueue_pending_op(account.clone(), pending_op("dup", "resource"))
        .await
        .unwrap();
    let again = store
        .enqueue_pending_op(account.clone(), pending_op("dup", "resource"))
        .await
        .unwrap();
    assert_eq!(first, again);
    let claimed = store
        .claim_pending_ops(account.clone(), lease_request("worker", 30), 10)
        .await
        .unwrap();
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].id, first);
}

/// `mark_pending_op` records the failure and ambiguous outcomes distinctly, not
/// only success — the outbox state machine's whole point.
///
/// The failure here is `Permanent`, which settles at once. A **retryable** one parks
/// instead of settling; that is
/// [`a_retryable_failure_comes_back_when_its_backoff_elapses`](super::queue::a_retryable_failure_comes_back_when_its_backoff_elapses).
pub(in crate::contract) async fn outcomes_record_failure_and_ambiguity<S: Store + StoreRead>(
    store: &S,
    _clock: &ManualClock,
) {
    let account = acct("acct-outcomes");
    // Two ops on separate resources, so both are runnable in one claim.
    store
        .enqueue_pending_op(account.clone(), pending_op("fail-1", "res-fail"))
        .await
        .unwrap();
    store
        .enqueue_pending_op(account.clone(), pending_op("amb-1", "res-amb"))
        .await
        .unwrap();
    let claimed = store
        .claim_pending_ops(account.clone(), lease_request("worker", 300), 10)
        .await
        .unwrap();
    assert_eq!(claimed.len(), 2);

    for leased in &claimed {
        let is_failure = leased.op.idempotency_key.as_str() == "fail-1";
        let outcome = if is_failure {
            PendingOutcome::Failed {
                class: FailureClass::Permanent,
                retry_after: None,
            }
        } else {
            PendingOutcome::NeedsConfirmation {
                detail: "post-DATA timeout".to_owned(),
            }
        };
        store.mark_pending_op(&leased.lease, outcome).await.unwrap();
        let expected = if is_failure {
            PendingOpState::Failed
        } else {
            PendingOpState::NeedsConfirmation
        };
        assert_eq!(
            store.pending_op_state(leased.id).await.unwrap(),
            Some(expected)
        );
    }
}

/// An op id with no row has no state and cannot be marked: a lease naming it is
/// rejected as stale rather than silently applied.
pub(in crate::contract) async fn unknown_op_is_rejected_and_stateless<S: Store + StoreRead>(
    store: &S,
    _clock: &ManualClock,
) {
    let account = acct("acct-unknown-op");
    let missing = PendingOpId::new(4_242);
    assert_eq!(store.pending_op_state(missing).await.unwrap(), None);

    // A lease minted for an op that never persisted (e.g. a resurrected worker
    // holding a stale handle) must be rejected, not applied.
    let lease = OpLease::new(
        account,
        missing,
        FenceToken::initial().bump(),
        WorkerId::new("ghost"),
        "2026-01-01T00:00:00Z".parse().expect("valid instant"),
    );
    let rejected = store
        .mark_pending_op(
            &lease,
            PendingOutcome::Succeeded {
                provider_key: pk("server-x"),
            },
        )
        .await
        .expect_err("marking an unknown op must be rejected");
    assert_eq!(rejected, StoreError::StaleLease);
}

/// `claim_pending_ops` returns at most `limit` ops even when more are runnable.
pub(in crate::contract) async fn claim_respects_limit<S: Store + StoreRead>(
    store: &S,
    _clock: &ManualClock,
) {
    let account = acct("acct-limit");
    store
        .enqueue_pending_op(account.clone(), pending_op("a", "res-a"))
        .await
        .unwrap();
    store
        .enqueue_pending_op(account.clone(), pending_op("b", "res-b"))
        .await
        .unwrap();
    // Both are runnable (distinct resources, no deps), but the limit caps the batch.
    let claimed = store
        .claim_pending_ops(account.clone(), lease_request("worker", 300), 1)
        .await
        .unwrap();
    assert_eq!(claimed.len(), 1);
}

/// Withdrawing an op withdraws what waits on it, however far down the chain: none of it could
/// ever be claimed, so it would stay listed for ever.
pub(in crate::contract) async fn withdrawing_an_op_withdraws_what_waits_on_it<
    S: Store + StoreRead,
>(
    store: &S,
) {
    let account = acct("dependents");
    let op = |key: &str, on: Option<PendingOpId>| {
        let mut op = pending_op(key, key);
        op.depends_on.extend(on);
        store.enqueue_pending_op(account.clone(), op)
    };
    let first = op("first", None).await.unwrap();
    let second = op("second", Some(first)).await.unwrap();
    let third = op("third", Some(second)).await.unwrap();
    let other = op("other", None).await.unwrap();

    let refusal = store
        .cancel_pending_op(account.clone(), first)
        .await
        .unwrap();

    assert_eq!(refusal, None);
    for gone in [first, second, third] {
        assert_eq!(
            store.pending_op_state(gone).await.unwrap(),
            Some(PendingOpState::Cancelled)
        );
    }
    let listed = store.list_pending_ops(account).await.unwrap();
    assert_eq!(listed.iter().map(|row| row.id).collect::<Vec<_>>(), [other]);
}
