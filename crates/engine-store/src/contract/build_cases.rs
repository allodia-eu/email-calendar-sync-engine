//! A store that one build of the host leaves and another opens: a scope holding items the first
//! could not read is read afresh, once, and no other scope is.

use std::collections::BTreeSet;

use engine_core::{
    sync::{SyncScope, SyncState, SyncUpdate},
    version::CollectionTag,
};

use super::{TestObject, acct, email_scope, event_scope, lease_request, pk};
use crate::{
    apply::{ApplyBatch, DerivedWrite},
    lease::{BuildId, SyncLease},
    read::StoreRead,
    store::Store,
};

fn build(id: &str) -> Option<BuildId> {
    BuildId::new(id)
}

fn scope() -> SyncScope {
    event_scope(&acct("acct-build"))
}

/// A pass that reads the scope afresh: `a` is read, `b` is there and is not.
fn fresh() -> SyncUpdate<TestObject> {
    SyncUpdate::snapshot(
        vec![TestObject::new("a", "read")],
        BTreeSet::from([pk("a"), pk("b")]),
    )
}

fn delta() -> SyncUpdate<TestObject> {
    SyncUpdate::delta(vec![], vec![])
}

async fn claim<S: Store>(store: &S, scope: &SyncScope) -> SyncLease {
    let request = lease_request("worker", 30);
    let claim = store.claim_sync_scope(scope.account().clone(), scope, request);
    claim.await.unwrap().lease
}

/// Commits a pass, with a cursor and a collection tag.
async fn commit<S: Store>(
    store: &S,
    lease: SyncLease,
    update: &SyncUpdate<TestObject>,
    unreadable: bool,
) {
    let (derived, cursor) = (DerivedWrite::empty(), SyncState::new("cursor"));
    let tag = CollectionTag::new("tag");
    let batch = ApplyBatch::new(update, &derived, &[], &cursor)
        .with_collection_tag(Some(&tag))
        .with_unreadable(unreadable);
    store.apply_sync_update(&lease, batch).await.unwrap();
    store.release_sync_scope(lease).await.unwrap();
}

async fn pass<S: Store>(
    store: &S,
    scope: &SyncScope,
    update: &SyncUpdate<TestObject>,
    unreadable: bool,
) {
    let lease = claim(store, scope).await;
    commit(store, lease, update, unreadable).await;
}

/// Whether the scope's next pass follows a cursor. The collection tag must agree: one left behind
/// would have the next pass skip the scope.
async fn follows<S: Store + StoreRead>(store: &S, scope: &SyncScope) -> bool {
    let state = store.load_sync_state(scope.account().clone(), scope);
    let follows = state.await.unwrap().is_some();
    let tag = store.collection_tag(scope).await.unwrap();
    assert_eq!(tag.is_some(), follows, "the tag goes with the cursor");
    follows
}

pub(super) async fn another_build_rereads_what_one_could_not_read<S, F>(open: &F)
where
    S: Store + StoreRead,
    F: Fn(Option<S>, Option<BuildId>) -> S,
{
    let (scope, other) = (scope(), email_scope(&acct("acct-build")));
    let store = open(None, build("A"));
    let whole = SyncUpdate::snapshot(vec![TestObject::new("b", "old")], BTreeSet::from([pk("b")]));
    pass(&store, &scope, &whole, false).await;
    pass(&store, &other, &whole, false).await;
    pass(&store, &scope, &fresh(), true).await;

    let store = open(Some(store), build("A"));
    assert!(follows(&store, &scope).await, "the same build goes on");

    // An older pass is fenced off, or it would write its cursor back over the clear.
    let held = claim(&store, &scope).await;
    let store = open(Some(store), build("B"));
    assert!(!follows(&store, &scope).await, "another build reads afresh");
    assert!(follows(&store, &other).await, "and only what was skipped");
    let (derived, cursor) = (DerivedWrite::empty(), SyncState::new("late"));
    let late = delta();
    let late = ApplyBatch::new(&late, &derived, &[], &cursor);
    assert!(store.apply_sync_update(&held, late).await.is_err());

    // The pass reading it afresh is not fenced off by a second opener of the same build. It still
    // cannot read `b`, so the note names the new build, which does not read it afresh again.
    let held = claim(&store, &scope).await;
    let store = open(Some(store), build("B"));
    commit(&store, held, &fresh(), true).await;
    let store = open(Some(store), build("B"));
    assert!(follows(&store, &scope).await, "once for each build");
    let objects = store.scope_objects(&scope).await.unwrap();
    assert_eq!(objects.len(), 2, "what could not be read stays stored");

    // A build that reads everything leaves no note.
    let store = open(Some(store), build("C"));
    assert!(!follows(&store, &scope).await);
    pass(&store, &scope, &fresh(), false).await;
    let store = open(Some(store), build("D"));
    assert!(follows(&store, &scope).await, "nothing is skipped any more");
}

pub(super) async fn a_delta_notes_what_it_skips_and_clears_no_note<S, F>(open: &F)
where
    S: Store + StoreRead,
    F: Fn(Option<S>, Option<BuildId>) -> S,
{
    let scope = scope();
    let store = open(None, build("A"));
    pass(&store, &scope, &fresh(), false).await;
    // A delta that reads all it is given does not say the skipped item can be read.
    pass(&store, &scope, &delta(), true).await;
    pass(&store, &scope, &delta(), false).await;
    let store = open(Some(store), build("B"));
    assert!(
        !follows(&store, &scope).await,
        "the first delta's note stands"
    );
}

/// `A` still runs after `B` took the store over, and its delta skips what `B` could read. The suite
/// has one handle at a time, so `A` opens the store again to do it.
pub(super) async fn a_delta_of_an_older_build_brings_one_more_fresh_read<S, F>(open: &F)
where
    S: Store + StoreRead,
    F: Fn(Option<S>, Option<BuildId>) -> S,
{
    let scope = scope();
    let store = open(None, build("A"));
    pass(&store, &scope, &fresh(), true).await;
    let store = open(Some(store), build("B"));
    pass(&store, &scope, &fresh(), true).await;
    let store = open(Some(store), build("A"));
    pass(&store, &scope, &delta(), true).await;
    // Neither a further skip nor a delta that reads everything takes it back.
    pass(&store, &scope, &delta(), true).await;
    pass(&store, &scope, &delta(), false).await;

    let store = open(Some(store), build("B"));
    assert!(!follows(&store, &scope).await, "`B` reads what `A` skipped");
    pass(&store, &scope, &fresh(), true).await;
    let store = open(Some(store), build("B"));
    assert!(follows(&store, &scope).await, "once");
}

pub(super) async fn only_a_named_build_writes_or_acts_on_a_note<S, F>(open: &F)
where
    S: Store + StoreRead,
    F: Fn(Option<S>, Option<BuildId>) -> S,
{
    let scope = scope();
    let store = open(None, None);
    pass(&store, &scope, &fresh(), true).await;
    let store = open(Some(store), build("A"));
    assert!(follows(&store, &scope).await, "no build was noted");

    pass(&store, &scope, &fresh(), true).await;
    let store = open(Some(store), None);
    assert!(follows(&store, &scope).await, "no build to compare with");
    pass(&store, &scope, &fresh(), true).await;
    let store = open(Some(store), build("B"));
    assert!(!follows(&store, &scope).await, "the note of `A` stayed");
}

pub(super) async fn forgetting_a_scope_drops_its_note<S, F>(open: &F)
where
    S: Store + StoreRead,
    F: Fn(Option<S>, Option<BuildId>) -> S,
{
    let scope = scope();
    let store = open(None, build("A"));
    pass(&store, &scope, &fresh(), true).await;
    let lease = claim(&store, &scope).await;
    store.forget_scope(lease).await.unwrap();
    // A delta, which keeps whatever note is there.
    pass(&store, &scope, &delta(), false).await;
    let store = open(Some(store), build("B"));
    assert!(follows(&store, &scope).await);
}
