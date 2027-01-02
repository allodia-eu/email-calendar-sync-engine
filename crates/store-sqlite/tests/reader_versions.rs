//! A scope is read again when the reader of its kind has another version than the one that
//! recorded its cursor, and no other scope is.

use core::time::Duration;
use std::path::Path;

use engine_core::{
    ids::ProviderKey,
    sync::{Keyed, NoPatch, SyncObject, SyncScope, SyncState, SyncUpdate},
    version::CollectionTag,
};
use engine_store::{
    ApplyBatch, DerivedWrite, LeaseRequest, ManualClock, Store, StoreError, StoreRead, SyncLease,
    WorkerId,
};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use store_sqlite::SqliteStore;
use synced_scopes::scopes;

mod synced_scopes;

#[derive(Serialize, Deserialize)]
struct Object {
    key: ProviderKey,
}

impl Keyed for Object {
    fn provider_key(&self) -> &ProviderKey {
        &self.key
    }
}

impl SyncObject for Object {
    type Patch = NoPatch;
}

type Sqlite = SqliteStore<ManualClock>;

fn open(path: &Path) -> Sqlite {
    let clock = ManualClock::new("2026-07-01T00:00:00Z".parse().expect("instant"));
    SqliteStore::open(path, clock).expect("open")
}

fn request() -> LeaseRequest {
    LeaseRequest::new(WorkerId::new("worker"), Duration::from_mins(5))
}

/// Commits one object, `cursor` and a collection tag.
async fn commit(
    store: &Sqlite,
    lease: &SyncLease,
    cursor: Option<&SyncState>,
) -> Result<(), StoreError> {
    let key = ProviderKey::new("o1").expect("key");
    let update = SyncUpdate::delta(vec![Object { key }], vec![]);
    let derived = DerivedWrite::empty();
    let tag = CollectionTag::new("tag-1");
    let batch =
        ApplyBatch::with_cursor(&update, &derived, &[], cursor).with_collection_tag(Some(&tag));
    store.apply_sync_update(lease, batch).await.map(drop)
}

async fn sync(store: &Sqlite, scope: &SyncScope, cursor: &SyncState) {
    let claim = store
        .claim_sync_scope(scope.account().clone(), scope, request())
        .await
        .expect("claim");
    commit(store, &claim.lease, Some(cursor))
        .await
        .expect("commit");
    store
        .release_sync_scope(claim.lease)
        .await
        .expect("release");
}

/// Leaves the Graph calendars as a build one reader version behind this one would.
fn read_by_an_older_graph_calendar_reader(path: &Path) {
    let marked = Connection::open(path)
        .expect("raw open")
        .execute(
            "UPDATE sync_scope SET reader_version = reader_version - 1
              WHERE scope_key LIKE '{\"GraphCalendar\":%'",
            [],
        )
        .expect("mark");
    assert!(marked > 0);
}

fn is_graph_calendar(scope: &SyncScope) -> bool {
    matches!(scope, SyncScope::GraphCalendar { .. })
}

#[tokio::test]
async fn another_reader_version_reads_its_own_kind_again_and_no_other() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("store.db");
    let store = open(&path);
    for (scope, cursor) in &scopes() {
        sync(&store, scope, cursor).await;
    }
    drop(store);
    read_by_an_older_graph_calendar_reader(&path);

    let store = open(&path);
    for (scope, cursor) in scopes() {
        let account = scope.account().clone();
        let expected = (!is_graph_calendar(&scope)).then_some(cursor);
        let state = store.load_sync_state(account.clone(), &scope).await;
        assert_eq!(state.expect("state"), expected, "{scope:?}");
        // The tag goes with the cursor, or a calendar that has not changed is skipped.
        let tag = store.collection_tag(&scope).await.expect("tag");
        assert_eq!(tag.is_some(), expected.is_some(), "{scope:?}");
        let claim = store.claim_sync_scope(account, &scope, request()).await;
        assert_eq!(claim.expect("claim").state, expected, "{scope:?}");
        // What is stored stays readable until the snapshot replaces it.
        assert_eq!(store.object_keys(&scope).await.expect("keys").len(), 1);
    }
}

/// A snapshot broken off before its last page has recorded no cursor, so the scope is still to be
/// read again; the one that ends records this build's version with its cursor.
#[tokio::test]
async fn a_scope_counts_as_read_again_once_a_pass_records_its_cursor() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("store.db");
    let (scope, cursor) = scopes()
        .into_iter()
        .find(|(scope, _)| is_graph_calendar(scope))
        .expect("a Graph calendar");
    sync(&open(&path), &scope, &cursor).await;
    read_by_an_older_graph_calendar_reader(&path);

    let store = open(&path);
    let account = scope.account().clone();
    let claim = store
        .claim_sync_scope(account.clone(), &scope, request())
        .await
        .expect("claim");
    commit(&store, &claim.lease, None).await.expect("a page");
    store
        .release_sync_scope(claim.lease)
        .await
        .expect("release");
    let state = store.load_sync_state(account.clone(), &scope).await;
    assert_eq!(state.expect("state"), None);

    sync(&store, &scope, &cursor).await;
    let state = open(&path).load_sync_state(account, &scope).await;
    assert_eq!(state.expect("state"), Some(cursor));
}

/// Two openers of one store: a pass that began before the scope was claimed to be read again
/// cannot commit its cursor over what the new pass records.
#[tokio::test]
async fn a_pass_from_before_the_re_read_cannot_commit_over_it() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("store.db");
    let (scope, cursor) = scopes()
        .into_iter()
        .find(|(scope, _)| is_graph_calendar(scope))
        .expect("a Graph calendar");
    let (older, newer) = (open(&path), open(&path));
    sync(&older, &scope, &cursor).await;
    let account = scope.account().clone();
    let running = older
        .claim_sync_scope(account.clone(), &scope, request())
        .await
        .expect("claim");
    read_by_an_older_graph_calendar_reader(&path);

    newer.abandon_sync_leases().await.expect("abandon");
    let claim = newer
        .claim_sync_scope(account.clone(), &scope, request())
        .await
        .expect("claim");
    assert_eq!(claim.state, None);
    let late = commit(&older, &running.lease, Some(&cursor)).await;
    assert!(matches!(late, Err(StoreError::StaleLease)), "{late:?}");
    let state = newer.load_sync_state(account, &scope).await;
    assert_eq!(state.expect("state"), None);
}

/// The store of a build with a later reader, claimed by this one and given back. A page that
/// records no cursor leaves objects as this build reads them, so the later build's cursor must not
/// be there for it to go on from: its delta would never bring those objects again.
#[tokio::test]
async fn a_claim_drops_the_cursor_another_reader_version_recorded() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("store.db");
    let (scope, cursor) = scopes()
        .into_iter()
        .find(|(scope, _)| is_graph_calendar(scope))
        .expect("a Graph calendar");
    let store = open(&path);
    sync(&store, &scope, &cursor).await;
    let later = scope.reader_version() + 1;
    let raw = Connection::open(&path).expect("raw open");
    raw.execute("UPDATE sync_scope SET reader_version = ?1", [later])
        .expect("mark");
    let held_by_the_later_reader = || -> i64 {
        raw.query_row(
            "SELECT count(*) FROM sync_scope
              WHERE reader_version = ?1 AND (cursor IS NOT NULL OR collection_tag IS NOT NULL)",
            [later],
            |r| r.get(0),
        )
        .expect("count")
    };

    // Reading without a claim changes nothing: no object is written under it.
    let account = scope.account().clone();
    let state = store.load_sync_state(account.clone(), &scope).await;
    assert_eq!(state.expect("state"), None);
    assert_eq!(store.collection_tag(&scope).await.expect("tag"), None);
    assert_eq!(held_by_the_later_reader(), 1);

    let claim = store
        .claim_sync_scope(account, &scope, request())
        .await
        .expect("claim");
    commit(&store, &claim.lease, None).await.expect("a page");
    store
        .release_sync_scope(claim.lease)
        .await
        .expect("release");
    assert_eq!(held_by_the_later_reader(), 0);
}
