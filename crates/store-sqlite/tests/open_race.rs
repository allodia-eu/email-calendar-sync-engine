//! Many openers of one store at once: threads of one process, or an app and its background task,
//! may all find the file new, and each must get a store that works.

use std::sync::Barrier;

use engine_store::{ManualClock, StoreRead};
use store_sqlite::SqliteStore;

const OPENERS: usize = 8;
const ROUNDS: usize = 20;

fn clock() -> ManualClock {
    ManualClock::new("2026-01-01T00:00:00Z".parse().expect("instant"))
}

#[tokio::test]
async fn every_opener_of_one_new_store_gets_it() {
    for round in 0..ROUNDS {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("store.db");
        let start = Barrier::new(OPENERS);
        let opened: Vec<_> = std::thread::scope(|scope| {
            let openers: Vec<_> = (0..OPENERS)
                .map(|_| {
                    scope.spawn(|| {
                        start.wait();
                        SqliteStore::open(&path, clock())
                    })
                })
                .collect();
            openers
                .into_iter()
                .map(|opener| opener.join().expect("no opener panics"))
                .collect()
        });
        for store in opened {
            let store = store.unwrap_or_else(|err| panic!("round {round}: {err}"));
            let status = store.schema_status().await.expect("status");
            assert_eq!(status.version, status.expected);
        }
    }
}

/// A store that needs no upgrade is opened beside a writer, such as another process committing a
/// sync, rather than after it.
#[test]
fn a_current_store_opens_while_another_connection_writes() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("store.db");
    drop(SqliteStore::open(&path, clock()).expect("a new store"));
    let writer = rusqlite::Connection::open(&path).expect("open");
    writer.execute_batch("BEGIN IMMEDIATE;").expect("lock");

    // Waiting for the writer would end in a failure: it does not finish.
    SqliteStore::open(&path, clock()).expect("opens beside the writer");
}
