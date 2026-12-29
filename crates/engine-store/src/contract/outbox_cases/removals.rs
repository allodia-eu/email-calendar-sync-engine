//! A move, a delete or a report stays listed from the moment it is queued until a sync has shown
//! what it did, and the watcher is told as it enters and leaves the list.

use core::time::Duration;

use engine_core::{
    error::FailureClass,
    ids::AccountId,
    sync::{SyncScope, SyncState, SyncUpdate},
    time::UtcDateTime,
    write::{PendingOpId, PendingOutcome},
};

use super::{
    super::{
        TestObject, acct, email_scope, lease_request, pending_op, pk,
        scope_cases::{apply_in, other_scope},
        watch_cases::Told,
    },
    keyword_edits::{accepted, refused, settle},
    let_go::unknown,
};
use crate::{
    apply::{ApplyBatch, DerivedWrite},
    lease::{Clock, ManualClock},
    outbox::PendingOpState,
    read::StoreRead,
    store::Store,
};

/// Stores message `m1` in each of `scopes`.
async fn held_in<S: Store + StoreRead>(store: &S, account: &AccountId, scopes: &[SyncScope]) {
    for scope in scopes {
        let mail = [("m1", None, ["inbox"].as_slice())];
        apply_in(store, account, scope, "s1", &mail).await;
    }
}

/// Queues a move of `m1`, which carries no change the store could show.
async fn remove<S: Store>(store: &S, account: &AccountId, name: &str) -> PendingOpId {
    let op = pending_op(name, "mail:m1");
    store.enqueue_pending_op(account.clone(), op).await.unwrap()
}

/// A commit of a pass of `scope` that began at `began`, and `ends` with it, in which the server no
/// longer lists `gone`.
pub(super) async fn pass<S: Store>(
    store: &S,
    scope: &SyncScope,
    gone: &[&str],
    began: UtcDateTime,
    ends: bool,
) {
    let claim = store
        .claim_sync_scope(scope.account().clone(), scope, lease_request("sync", 300))
        .await
        .unwrap();
    let gone = gone.iter().map(|key| pk(key)).collect();
    let update = SyncUpdate::<TestObject>::delta(vec![], gone);
    let (derived, cursor) = (DerivedWrite::empty(), SyncState::new("s2"));
    let batch = ApplyBatch::new(&update, &derived, &[], &cursor);
    let batch = batch.observed_from(began).ending_pass(ends);
    store.apply_sync_update(&claim.lease, batch).await.unwrap();
    store.release_sync_scope(claim.lease).await.unwrap();
}

async fn listed<S: StoreRead>(store: &S, account: &AccountId) -> Vec<PendingOpId> {
    let rows = store.list_mail_edits(account.clone()).await.unwrap();
    rows.iter().map(|row| row.id).collect()
}

/// Accepted, or its answer lost: the op stays listed over a pass that began before it settled and
/// over a commit that does not end its pass, and leaves with the end of a later one, whether the
/// message went or the server never did it. It is settled all the while. A pass and an answer
/// within one second are told apart.
pub(in crate::contract) async fn a_removal_stays_listed_until_a_sync_has_shown_it<
    S: Store + StoreRead,
>(
    store: &S,
    clock: &ManualClock,
) {
    let cases: [(&str, PendingOutcome, PendingOpState, &[&str]); 3] = [
        (
            "accepted",
            accepted(&pk("m1")),
            PendingOpState::Succeeded,
            &["m1"],
        ),
        ("lost-made", unknown(), PendingOpState::Cancelled, &["m1"]),
        ("lost-not-made", unknown(), PendingOpState::Cancelled, &[]),
    ];
    let told = Told::of(store);
    for (name, outcome, state, gone) in cases {
        let account = acct(&format!("acct-removal-{name}"));
        let scope = email_scope(&account);
        held_in(store, &account, core::slice::from_ref(&scope)).await;
        told.keys(&account);
        let op = remove(store, &account, name).await;
        assert_eq!(told.keys(&account), ["m1"]);
        let before = clock.now();
        clock.advance(Duration::from_millis(120));
        settle(store, &account, op, outcome).await;
        told.keys(&account);

        clock.advance(Duration::from_millis(120));
        pass(store, &scope, &[], before, true).await;
        pass(store, &scope, &[], clock.now(), false).await;
        assert_eq!(listed(store, &account).await, [op], "{name}");
        assert_eq!(told.keys(&account), [""; 0]);
        assert_eq!(store.pending_op_state(op).await.unwrap(), Some(state));
        let outstanding = store.list_pending_ops(account.clone()).await.unwrap();
        assert!(outstanding.is_empty(), "nothing is left to send");

        pass(store, &scope, gone, clock.now(), true).await;
        assert_eq!(listed(store, &account).await, [], "{name}");
        assert_eq!(told.keys(&account), ["m1"]);
        let left = store.object_keys(&scope).await.unwrap().len();
        assert_eq!(left, 1 - gone.len(), "{name}");
    }
}

/// Refused for good or withdrawn: nothing is to come, so the op leaves at once.
pub(in crate::contract) async fn a_removal_that_will_not_happen_leaves_at_once<
    S: Store + StoreRead,
>(
    store: &S,
    _clock: &ManualClock,
) {
    let account = acct("acct-removal-refused");
    held_in(store, &account, &[email_scope(&account)]).await;
    let told = Told::of(store);
    let op = remove(store, &account, "refused").await;
    told.keys(&account);
    settle(store, &account, op, refused(FailureClass::Permanent)).await;
    assert_eq!(listed(store, &account).await, []);
    assert_eq!(told.keys(&account), ["m1"]);

    let op = remove(store, &account, "withdrawn").await;
    told.keys(&account);
    store.cancel_pending_op(account.clone(), op).await.unwrap();
    assert_eq!(listed(store, &account).await, []);
    assert_eq!(told.keys(&account), ["m1"]);
}

/// A message two folders hold, as where a move keeps its key and the destination syncs first: the
/// op leaves with the pass after which no other folder holds the message.
pub(in crate::contract) async fn a_removal_waits_for_every_folder_that_holds_the_message<
    S: Store + StoreRead,
>(
    store: &S,
    clock: &ManualClock,
) {
    let account = acct("acct-removal-two");
    let (left, reached) = (email_scope(&account), other_scope(&account));
    held_in(store, &account, &[left.clone(), reached.clone()]).await;
    let op = remove(store, &account, "move").await;
    settle(store, &account, op, accepted(&pk("m1"))).await;
    clock.advance(Duration::from_millis(120));

    pass(store, &reached, &[], clock.now(), true).await;
    assert_eq!(
        listed(store, &account).await,
        [op],
        "the folder left has not said"
    );
    pass(store, &left, &["m1"], clock.now(), true).await;
    assert_eq!(listed(store, &account).await, [op], "the other holds it");
    pass(store, &reached, &[], clock.now(), true).await;
    assert_eq!(listed(store, &account).await, []);
}
