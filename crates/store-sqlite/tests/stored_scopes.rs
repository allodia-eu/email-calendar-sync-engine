//! The bytes a sync scope is stored under, and the cursor beside them.
//!
//! A scope's stored key is the JSON of its [`SyncScope`], and it is the primary key its cursor is
//! found by. A key that changes by one byte is a scope the store has never seen: the account is
//! fetched again from the start, and the old rows stay behind. `tests/fixtures/stored_scopes.jsonl`
//! holds the bytes of every shape the adapters construct, and these tests hold the store to them.

use core::time::Duration;
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use engine_core::{
    ids::ProviderKey,
    sync::{
        JmapDataType, Keyed, MailboxWindows, NoPatch, StampedCursor, SyncObject, SyncScope,
        SyncState, SyncUpdate,
    },
};
use engine_store::{ApplyBatch, DerivedWrite, LeaseRequest, ManualClock, Store, WorkerId};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use store_sqlite::SqliteStore;
use synced_scopes::{mailbox, scopes, since};

mod synced_scopes;

/// One `sync_scope` row as stored. JSON escaping is exact, so each string is the column's bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Row {
    scope_key: String,
    account: String,
    cursor: String,
}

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

/// Names every shape of scope once, as the arms of an exhaustive match and as a list. A variant
/// added to [`SyncScope`] or to [`JmapDataType`] does not compile until it has an arm here, and an
/// arm under `synced` is a name in [`SYNCED`], for which [`every_synced_shape_has_a_row`] wants a
/// scope and a recorded row.
macro_rules! shapes {
    (
        synced: { $($synced:pat => $name:literal,)+ }
        not_synced: { $($unsynced:pat => $other:literal,)+ }
    ) => {
        /// The shapes an adapter constructs.
        const SYNCED: &[&str] = &[$($name),+];

        fn shape(scope: &SyncScope) -> &'static str {
            use JmapDataType as Type;
            use SyncScope as Scope;
            match scope {
                $($synced => $name,)+
                $($unsynced => $other,)+
            }
        }
    };
}

shapes! {
    synced: {
        Scope::JmapType { data_type: Type::Email, .. } => "JmapType Email",
        Scope::JmapType { data_type: Type::Mailbox, .. } => "JmapType Mailbox",
        Scope::JmapType { data_type: Type::Calendar, .. } => "JmapType Calendar",
        Scope::JmapType { data_type: Type::CalendarEvent, .. } => "JmapType CalendarEvent",
        Scope::JmapType { data_type: Type::AddressBook, .. } => "JmapType AddressBook",
        Scope::JmapType { data_type: Type::ContactCard, .. } => "JmapType ContactCard",
        Scope::ImapMailboxList { .. } => "ImapMailboxList",
        Scope::ImapMailbox { .. } => "ImapMailbox",
        Scope::DavCollectionList { .. } => "DavCollectionList",
        Scope::DavCollection { .. } => "DavCollection",
        Scope::GraphFolderList { .. } => "GraphFolderList",
        Scope::GraphFolder { .. } => "GraphFolder",
        Scope::GraphCalendarList { .. } => "GraphCalendarList",
        Scope::GraphCalendar { .. } => "GraphCalendar",
        Scope::GraphContactFolderList { .. } => "GraphContactFolderList",
        Scope::GraphContacts { .. } => "GraphContacts",
        Scope::GraphOrgContacts { .. } => "GraphOrgContacts",
        Scope::GraphDirectoryUsers { .. } => "GraphDirectoryUsers",
        Scope::GmailMessages { .. } => "GmailMessages",
        Scope::GmailLabelList { .. } => "GmailLabelList",
        Scope::GoogleCalendarList { .. } => "GoogleCalendarList",
        Scope::GoogleCalendar { .. } => "GoogleCalendar",
        Scope::GoogleContactSourceList { .. } => "GoogleContactSourceList",
        Scope::GoogleContacts { .. } => "GoogleContacts",
        Scope::GoogleOtherContacts { .. } => "GoogleOtherContacts",
        Scope::GoogleDirectoryPeople { .. } => "GoogleDirectoryPeople",
        Scope::GoogleContactGroups { .. } => "GoogleContactGroups",
        Scope::CardDavAddressBookList { .. } => "CardDavAddressBookList",
        Scope::CardDavAddressBook { .. } => "CardDavAddressBook",
    }
    not_synced: {
        Scope::JmapType { data_type: Type::Thread, .. } => "JmapType Thread",
        Scope::JmapType { data_type: Type::EmailSubmission, .. } => "JmapType EmailSubmission",
        Scope::JmapType { data_type: Type::Other(_), .. } => "JmapType of a type the engine does not name",
    }
}

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/stored_scopes.jsonl")
}

fn recorded() -> Vec<Row> {
    std::fs::read_to_string(fixture())
        .expect("fixture")
        .lines()
        .map(|line| serde_json::from_str(line).expect("row"))
        .collect()
}

fn open(path: &Path) -> SqliteStore<ManualClock> {
    let clock = ManualClock::new("2026-07-01T00:00:00Z".parse().expect("instant"));
    SqliteStore::open(path, clock).expect("open")
}

fn request() -> LeaseRequest {
    LeaseRequest::new(WorkerId::new("worker"), Duration::from_mins(5))
}

/// Commits every scope's cursor through the store's own claim and apply, and reads the rows back
/// raw.
async fn written(path: &Path) -> Vec<Row> {
    let store = open(path);
    for (scope, cursor) in &scopes() {
        let claim = store
            .claim_sync_scope(scope.account().clone(), scope, request())
            .await
            .expect("claim");
        assert_eq!(claim.state, None, "{scope:?} is listed twice");
        let update = SyncUpdate::<Object>::delta(vec![], vec![]);
        let derived = DerivedWrite::empty();
        store
            .apply_sync_update(
                &claim.lease,
                ApplyBatch::new(&update, &derived, &[], cursor),
            )
            .await
            .expect("apply");
        store
            .release_sync_scope(claim.lease)
            .await
            .expect("release");
    }
    drop(store);
    Connection::open(path)
        .expect("raw open")
        .prepare("SELECT scope_key, account, cursor FROM sync_scope ORDER BY scope_key")
        .expect("prepare")
        .query_map([], |r| {
            Ok(Row {
                scope_key: r.get(0)?,
                account: r.get(1)?,
                cursor: r.get(2)?,
            })
        })
        .expect("query")
        .map(|row| row.expect("row"))
        .collect()
}

#[tokio::test]
async fn every_scope_is_stored_under_the_recorded_bytes() {
    let dir = tempfile::tempdir().expect("temp dir");
    let rows = written(&dir.path().join("store.db")).await;
    assert_eq!(rows, recorded());
}

/// The other direction: a store holding the recorded rows, written raw, finds each scope and hands
/// its cursor back unchanged. Whether the adapter can still read that cursor is its own test's to
/// say (`tests/fixtures/README.md` names them).
#[tokio::test]
async fn a_store_holding_the_recorded_rows_returns_every_cursor() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("store.db");
    drop(open(&path));
    let conn = Connection::open(&path).expect("raw open");
    for row in recorded() {
        let scope: SyncScope = serde_json::from_str(&row.scope_key).expect("a scope");
        conn.execute(
            "INSERT INTO sync_scope (scope_key, account, token, cursor, reader_version)
             VALUES (?1, ?2, 1, ?3, ?4)",
            (
                row.scope_key,
                row.account,
                row.cursor,
                scope.reader_version(),
            ),
        )
        .expect("insert");
    }
    drop(conn);

    let store = open(&path);
    for (scope, cursor) in scopes() {
        let claim = store
            .claim_sync_scope(scope.account().clone(), &scope, request())
            .await
            .expect("claim");
        assert_eq!(
            claim.state,
            Some(cursor),
            "{scope:?} is not found, or its cursor changed"
        );
    }
}

/// The sync layer's own part of a cursor, which it reads before an adapter sees the rest.
#[test]
fn the_recorded_email_cursors_give_back_the_depth_they_cover() {
    let read = |id: &str| {
        let row = recorded()
            .into_iter()
            .find(|row| row.account == id && row.scope_key.contains("\"Email\""))
            .expect("recorded");
        StampedCursor::parse(SyncState::new(row.cursor))
    };
    let archive = mailbox("Archive");
    let bare = read("jmap");
    assert_eq!(bare.cursor().as_str(), "sabcdr");
    assert_eq!(bare.covered(), &MailboxWindows::default());
    let windowed = read("jmap-window");
    assert_eq!(windowed.cursor().as_str(), "sabcds");
    assert_eq!(windowed.covered().account(), since("2026-04-01"));
    assert_eq!(windowed.covered().deepened().count(), 2);
    assert_eq!(windowed.target(), None);
    let widening = read("jmap-widening");
    assert_eq!(widening.cursor().as_str(), "sabcdt");
    assert_eq!(widening.covered(), windowed.covered());
    let target = widening.target().expect("a widening runs");
    assert_eq!(target.account(), since("2025-04-01"));
    assert!(target.deepened().any(|(mailbox, _)| *mailbox == archive));
    assert!(widening.is_band_begun());
}

#[test]
fn every_synced_shape_has_a_row() {
    let synced: BTreeSet<&str> = SYNCED.iter().copied().collect();
    let constructed: BTreeSet<&str> = scopes().iter().map(|(scope, _)| shape(scope)).collect();
    assert_eq!(constructed, synced, "scopes() against the shapes");
    let recorded: BTreeSet<&str> = recorded()
        .iter()
        .map(|row| shape(&serde_json::from_str(&row.scope_key).expect("a scope")))
        .collect();
    assert_eq!(recorded, synced, "the recorded rows against the shapes");
}

#[tokio::test]
#[ignore = "writes tests/fixtures/stored_scopes.jsonl"]
async fn record_the_stored_scopes() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut lines = String::new();
    for row in written(&dir.path().join("store.db")).await {
        lines.push_str(&serde_json::to_string(&row).expect("encode"));
        lines.push('\n');
    }
    std::fs::write(fixture(), lines).expect("write");
}
