//! Records the store file the upgrade test opens. Ignored: run it only on the commit that
//! precedes the href migration, as `tests/fixtures/README.md` says.

mod dav_world;

use engine_store::ManualClock;
use store_sqlite::SqliteStore;

#[tokio::test]
#[ignore = "writes tests/fixtures/dav_before_href_migration.db"]
async fn record_the_store_before_the_href_migration() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/dav_before_href_migration.db");
    let _ = std::fs::remove_file(&path);
    let clock = ManualClock::new("2026-07-01T00:00:00Z".parse().expect("instant"));
    let store = SqliteStore::open(&path, clock).expect("open");
    dav_world::build(&store).await;
    drop(store);
    let conn = rusqlite::Connection::open(&path).expect("raw open");
    let version: i64 = conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .expect("version");
    assert_eq!(
        version, 25,
        "record this on the commit before the href migration"
    );
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); VACUUM;")
        .expect("compact");
}
