//! An op still waiting when a newer op of the same thing has gone out, or may have: run now, it
//! would undo the later choice, so what the newer one replaced of it never runs.
//!
//! A newer op goes first only where nothing could run the older one: here it depends on a send that
//! is held. An earlier version of the engine let any waiting op be overtaken, and left files so.

use core::time::Duration;
use std::collections::BTreeSet;

use engine_core::{
    error::FailureClass,
    ids::AccountId,
    mail::{Keyword, SystemKeyword},
    write::{PendingOpId, PendingOpKind, PendingOutcome, StateEdit},
};

use super::{
    super::{acct, lease_request, pending_op_of, pk},
    interrupted::claim,
    keyword_edits::{
        FLAGGED, SEEN, accepted, flag, passes_over, queue, refused, settle, shown, stored,
    },
};
use crate::{
    lease::{Clock, ManualClock},
    outbox::{ClaimRejection, Confirmation, OpRejection, PendingOpClaim, PendingOpState},
    read::StoreRead,
    store::Store,
};

fn unknown() -> PendingOutcome {
    PendingOutcome::NeedsConfirmation {
        detail: "the reply never came".to_owned(),
    }
}

/// A send that is held until the host says what became of it. What depends on it waits, and lets
/// newer ops go first.
async fn held_send<S: Store>(store: &S, account: &AccountId) -> PendingOpId {
    let send = pending_op_of(PendingOpKind::MailSubmit, "held", "draft:held");
    let send = store.enqueue_pending_op(account.clone(), send).await;
    settle(store, account, *send.as_ref().unwrap(), unknown()).await;
    send.unwrap()
}

/// The host says that `send` was delivered: what depends on it can run.
async fn delivered<S: Store>(store: &S, account: &AccountId, send: PendingOpId) {
    let refusal = store
        .confirm_pending_op(account.clone(), send, Confirmation::Delivered)
        .await;
    assert_eq!(refusal, Ok(None));
}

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

/// As [`queue`], to run once `after` has succeeded.
async fn queue_after<S: Store>(
    store: &S,
    account: &AccountId,
    after: PendingOpId,
    name: &str,
    edit: StateEdit,
) -> PendingOpId {
    let resource = format!("mail:{}", edit.key.as_str());
    let mut op = pending_op_of(PendingOpKind::MailEdit, name, &resource).with_state_edit(edit);
    op.depends_on.push(after);
    store.enqueue_pending_op(account.clone(), op).await.unwrap()
}

/// `op` has nothing left to do: a read, a claim and a host all find it withdrawn.
async fn never_runs<S: Store + StoreRead>(store: &S, account: &AccountId, op: PendingOpId) {
    let listed = store.list_pending_ops(account.clone()).await.unwrap();
    assert!(listed.iter().all(|row| row.id != op), "{listed:?}");
    assert_eq!(
        store.pending_op_state(op).await.unwrap(),
        Some(PendingOpState::Cancelled)
    );
    let batch = store
        .claim_pending_ops(account.clone(), lease_request("drain", 300), 10)
        .await
        .unwrap();
    assert!(batch.iter().all(|leased| leased.id != op));
    assert_eq!(
        store
            .claim_pending_op(account.clone(), op, lease_request("drain", 300))
            .await
            .unwrap(),
        PendingOpClaim::Refused(ClaimRejection::Settled)
    );
    assert_eq!(
        store.retry_pending_op_now(account.clone(), op).await,
        Ok(Some(OpRejection::Settled))
    );
}

/// A flag that waits while its opposite is sent. However the later one ended, short
/// of a refusal, and whatever the server has said since, the flag does not run, and it stops being
/// shown.
#[allow(
    clippy::cognitive_complexity,
    reason = "one scenario: a table of outcomes, then the interrupted and refused cases, in order"
)]
pub(in crate::contract) async fn an_older_change_never_runs_over_a_newer_one<
    S: Store + StoreRead,
>(
    store: &S,
    clock: &ManualClock,
) {
    let key = pk("m1");
    for (name, outcome, server_speaks) in [
        ("acct-over-let-go", unknown(), false),
        ("acct-over-let-go-synced", unknown(), true),
        ("acct-over-accepted", accepted(&key), false),
    ] {
        let account = acct(name);
        stored(store, &account, &key, &[]).await;
        let send = held_send(store, &account).await;
        let older = queue_after(store, &account, send, "flag", flag(&key, true)).await;
        let newer = queue(store, &account, "unflag", flag(&key, false)).await;
        settle(store, &account, newer, outcome).await;
        assert_eq!(shown(store, &account).await, (false, false), "{name}");
        clock.advance(Duration::from_hours(1));
        if server_speaks {
            passes_over(store, &account, clock.now()).await;
            assert_eq!(shown(store, &account).await, (false, false), "{name}");
        }

        never_runs(store, &account, older).await;
        assert_eq!(shown(store, &account).await, (false, false), "{name}");
    }

    // The process died with the later one on its way, and start-up recovery lets it go.
    let account = acct("acct-over-interrupted");
    stored(store, &account, &key, &[]).await;
    let send = held_send(store, &account).await;
    let older = queue_after(store, &account, send, "flag", flag(&key, true)).await;
    let newer = queue(store, &account, "unflag", flag(&key, false)).await;
    let lease = claim(store, &account, newer, "driver").await;
    store.record_hand_over(&lease).await.unwrap();
    assert_ne!(store.recover_interrupted_ops().await.unwrap(), 0);
    assert_eq!(shown(store, &account).await, (false, false));
    never_runs(store, &account, older).await;

    // Refused for good, the later change was never made, so the older one stands.
    let account = acct("acct-over-refused");
    stored(store, &account, &key, &[]).await;
    let send = held_send(store, &account).await;
    let older = queue_after(store, &account, send, "flag", flag(&key, true)).await;
    let newer = queue(store, &account, "unflag", flag(&key, false)).await;
    settle(store, &account, newer, refused(FailureClass::Permanent)).await;
    delivered(store, &account, send).await;
    claim(store, &account, older, "drain").await;
}

/// Only what the newer change speaks for is taken off the older one; the rest of it still goes out.
pub(in crate::contract) async fn a_newer_change_takes_only_its_own_values<S: Store + StoreRead>(
    store: &S,
    _clock: &ManualClock,
) {
    let account = acct("acct-over-part");
    let key = pk("m1");
    stored(store, &account, &key, &[]).await;
    let both: BTreeSet<Keyword> = [SEEN, FLAGGED].map(Keyword::system).into();
    let older = StateEdit::keywords(key.clone(), &both, &BTreeSet::new());
    let send = held_send(store, &account).await;
    let older = queue_after(store, &account, send, "read-and-flag", older).await;
    let newer = queue(store, &account, "unflag", flag(&key, false)).await;
    settle(store, &account, newer, accepted(&key)).await;
    assert_eq!(shown(store, &account).await, (true, false));
    delivered(store, &account, send).await;

    let PendingOpClaim::Leased(leased) = store
        .claim_pending_op(account.clone(), older, lease_request("drain", 300))
        .await
        .unwrap()
    else {
        panic!("the read mark is still to be made");
    };
    let read: BTreeSet<Keyword> = [Keyword::system(SystemKeyword::Seen)].into();
    assert_eq!(
        leased.op.state_edit,
        Some(StateEdit::keywords(key.clone(), &read, &BTreeSet::new()))
    );
    store
        .mark_pending_op(&leased.lease, accepted(&key))
        .await
        .unwrap();
    assert_eq!(shown(store, &account).await, (true, false));
}

/// A change that shows nothing says only where a message goes or that it is gone, so any newer one
/// replaces it; so does a later save of the same draft, or the message it became.
pub(in crate::contract) async fn a_newer_op_replaces_what_it_repeats<S: Store + StoreRead>(
    store: &S,
    _clock: &ManualClock,
) {
    use PendingOpKind::{MailDraftPut, MailEdit, MailReport, MailSubmit};
    for (name, older, newer, outcome) in [
        ("acct-moved-twice", MailEdit, MailEdit, accepted(&pk("m1"))),
        ("acct-moved-reported", MailEdit, MailReport, unknown()),
        ("acct-saved-twice", MailDraftPut, MailDraftPut, unknown()),
        (
            "acct-saved-sent",
            MailDraftPut,
            MailSubmit,
            accepted(&pk("m1")),
        ),
    ] {
        let account = acct(name);
        let send = held_send(store, &account).await;
        let older = enqueue(store, &account, older, ("older", "one"), Some(send)).await;
        let newer = enqueue(store, &account, newer, ("newer", "one"), None).await;
        settle(store, &account, newer, outcome).await;
        never_runs(store, &account, older).await;
    }

    // A flag says nothing about where the message goes.
    let (account, key) = (acct("acct-moved-flagged"), pk("one"));
    let send = held_send(store, &account).await;
    let moved = enqueue(store, &account, MailEdit, ("move", "mail:one"), Some(send)).await;
    let flagged = queue(store, &account, "flag", flag(&key, true)).await;
    settle(store, &account, flagged, accepted(&key)).await;
    delivered(store, &account, send).await;
    claim(store, &account, moved, "drain").await;
}
