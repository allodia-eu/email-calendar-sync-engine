//! The step that gives every CalDAV and CardDAV href one spelling, run over a store that holds
//! them in the spellings three servers use.
//!
//! Two stores: the file an earlier build wrote (`tests/fixtures`), and one built here and rewound
//! to the schema version before the step, so it runs again over rows this build wrote.

#[path = "dav_world/check.rs"]
mod check;
mod dav_world;

use std::path::Path;

use check::{canonical, dav_keys, dump, not_dav, payload_ids};
use engine_store::ManualClock;
use rusqlite::Connection;
use store_sqlite::SqliteStore;

const BEFORE: i64 = 25;

fn open(path: &Path) -> SqliteStore<ManualClock> {
    let clock = ManualClock::new("2026-07-01T00:00:00Z".parse().expect("instant"));
    SqliteStore::open(path, clock).expect("open")
}

/// Takes a current store back to the schema before the step, so that opening it runs the step and
/// every later one again. Only a column has to go: the other later steps run over what is there.
fn rewind(conn: &Connection) {
    conn.execute_batch(&format!(
        "ALTER TABLE sync_scope DROP COLUMN unreadable_by; PRAGMA user_version = {BEFORE};"
    ))
    .expect("rewind");
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("dir");
    for entry in std::fs::read_dir(from).expect("read dir") {
        let entry = entry.expect("entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("type").is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).expect("copy");
        }
    }
}

/// Asserts everything the step promises of `conn`, and that running it again changes nothing.
fn assert_migrated(path: &Path, not_dav_before: &std::collections::BTreeSet<String>) {
    let conn = Connection::open(path).expect("raw open");
    let version: i64 = conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .expect("version");
    assert!(version > BEFORE, "the step did not run");

    let keys = dav_keys(&conn);
    assert!(keys.len() > 40, "the world is missing: {} keys", keys.len());
    for (place, key) in keys.iter().chain(payload_ids(&conn).iter()) {
        assert!(canonical(key), "{place} still holds {key}");
    }

    // The duplicates merged, keeping the listing's body and ETag.
    let objects = |scope: &str| -> i64 {
        conn.query_row(
            "SELECT count(*) FROM object WHERE scope_key LIKE ?1",
            [format!("%{scope}%")],
            |r| r.get(0),
        )
        .expect("count")
    };
    assert_eq!(objects("\"DavCollection\":{\"account\":\"stalwart\""), 3);
    assert_eq!(objects("\"DavCollection\":{\"account\":\"sabre\""), 3);
    assert_eq!(
        objects("\"CardDavAddressBook\":{\"account\":\"stalwart\""),
        2
    );
    assert_eq!(objects("\"CardDavAddressBook\":{\"account\":\"sabre\""), 2);
    let survivor: String = conn
        .query_row(
            "SELECT payload FROM object WHERE provider_key = '/dav/cal/carol@test.local/default/plus%2Beq%3D.ics'",
            [],
            |r| r.get(0),
        )
        .expect("the merged event");
    assert!(
        survivor.contains("etag-1"),
        "the listing's row did not survive"
    );
    assert!(survivor.contains("BEGIN:VCALENDAR"));
    let photos: i64 = conn
        .query_row(
            "SELECT count(*) FROM contact_photo WHERE account = 'stalwart'",
            [],
            |r| r.get(0),
        )
        .expect("count");
    assert_eq!(photos, 1);
    let derived: i64 = conn
        .query_row(
            "SELECT count(*) FROM event_index WHERE scope_key LIKE '%stalwart%'",
            [],
            |r| r.get(0),
        )
        .expect("count");
    assert_eq!(derived, 3, "the dropped row's derived rows went with it");

    // A queued write and the row it names agree.
    let event_ops: Vec<String> = {
        let mut stmt = conn
            .prepare("SELECT p.payload FROM pending_op o JOIN pending_op_payload p ON p.op_id = o.id WHERE o.account = 'stalwart' AND o.kind IN ('CalendarPatch', 'CalendarDelete')")
            .expect("prepare");
        stmt.query_map([], |r| r.get(0))
            .expect("query")
            .map(|r| r.expect("row"))
            .collect()
    };
    assert_eq!(event_ops.len(), 3);
    for payload in event_ops {
        let value: serde_json::Value = serde_json::from_str(&payload).expect("json");
        let id = value["event"].as_str().expect("event id");
        let known: i64 = conn
            .query_row(
                "SELECT count(*) FROM object WHERE provider_key = ?1",
                [id],
                |r| r.get(0),
            )
            .expect("count");
        // The create's own edit names an event the world never listed: only the others must.
        if !value.to_string().contains("stalwart-new") {
            assert_eq!(known, 1, "an op names {id}, which no row holds");
        }
    }

    // A card of an account that is not DAV stays as it was, and the rest of that account.
    let people: String = conn
        .query_row("SELECT payload FROM person", [], |r| r.get(0))
        .expect("person");
    assert!(people.contains("people/c1"));
    assert_eq!(
        &dump(&conn, not_dav),
        not_dav_before,
        "a row of the other account changed"
    );

    // The step never writes the cursor prefix, so the heal is the adapter's snapshot.
    let cursors: Vec<String> = conn
        .prepare("SELECT cursor FROM sync_scope")
        .expect("prepare")
        .query_map([], |r| r.get(0))
        .expect("query")
        .map(|r| r.expect("row"))
        .collect();
    assert!(cursors.iter().all(|c| c == "cursor-1"), "{cursors:?}");

    // Idempotent: run it again.
    let all = dump(&conn, |_, _| true);
    drop(conn);
    rewind(&Connection::open(path).expect("raw open"));
    drop(open(path));
    let again = Connection::open(path).expect("raw open");
    assert_eq!(dump(&again, |_, _| true), all, "a second run changed rows");
}

#[tokio::test]
async fn a_store_an_earlier_build_wrote_is_migrated() {
    let dir = tempfile::tempdir().expect("temp dir");
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let path = dir.path().join("store.db");
    std::fs::copy(fixtures.join("dav_before_href_migration.db"), &path).expect("copy db");
    copy_dir(
        &fixtures.join("dav_before_href_migration.db.blobs"),
        &dir.path().join("store.db.blobs"),
    );
    let raw = Connection::open(&path).expect("raw open");
    // At this build's normalizer, so opening it runs the schema steps and not the full re-read a
    // normalizer change brings, which clears every account's cursors.
    raw.execute(
        "UPDATE meta SET value = ?1 WHERE key = 'normalizer_version'",
        [engine_store::NORMALIZER_VERSION.to_string()],
    )
    .expect("normalizer");
    let before = dump(&raw, not_dav);
    drop(raw);
    assert!(!before.is_empty());
    drop(open(&path));
    assert_migrated(&path, &before);
}

#[tokio::test]
async fn a_store_this_build_wrote_is_migrated_when_the_step_runs_over_it() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("store.db");
    let store = open(&path);
    dav_world::build(&store).await;
    drop(store);
    let raw = Connection::open(&path).expect("raw open");
    // What no public call writes: an embedding, and a tag that would skip the healing sync.
    raw.execute(
        "INSERT INTO embedding (scope_key, provider_key, chunk_ix, model, dim, vector)
         SELECT scope_key, provider_key, 0, 'm', 1, x'00' FROM object
          WHERE provider_key = '/dav/cal/carol%40test.local/default/meeting.ics'",
        [],
    )
    .expect("embedding");
    raw.execute("UPDATE sync_scope SET collection_tag = 'tag-1'", [])
        .expect("tag");
    rewind(&raw);
    let before = dump(&raw, not_dav);
    drop(raw);
    drop(open(&path));
    assert_migrated(&path, &before);
    let raw = Connection::open(&path).expect("raw open");
    let tags: Vec<Option<String>> = raw
        .prepare("SELECT collection_tag FROM sync_scope ORDER BY scope_key")
        .expect("prepare")
        .query_map([], |r| r.get(0))
        .expect("query")
        .map(|r| r.expect("row"))
        .collect();
    // Nine scopes: eight DAV ones lose the tag (the listing would otherwise skip the healing
    // sync), the other account's keeps it.
    assert_eq!(tags.iter().filter(|t| t.is_none()).count(), 8, "{tags:?}");
    assert_eq!(tags.iter().filter(|t| t.is_some()).count(), 1);
}
