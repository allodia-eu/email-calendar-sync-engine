//! v30: the reader version of each scope's cursor, in place of one number for the whole store.

use engine_core::{
    ids::{AccountId, CalendarId, MailboxId},
    sync::SyncScope,
};
use engine_store::{ManualClock, Store};
use rusqlite::Connection;

use super::*;
use crate::{SqliteStore, convert::scope_key};

fn scopes() -> [SyncScope; 2] {
    let account = AccountId::try_from("a").unwrap();
    [
        SyncScope::ImapMailbox {
            account: account.clone(),
            mailbox: MailboxId::try_from("INBOX").unwrap(),
        },
        SyncScope::GraphCalendar {
            account,
            calendar: CalendarId::try_from("c").unwrap(),
        },
    ]
}

/// Opens a v29 store whose `meta` holds `engine_wide`, and says which scopes keep their cursor.
async fn kept_from(engine_wide: Option<&str>) -> Vec<bool> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.db");
    let mut conn = Connection::open(&path).unwrap();
    migrate_to(&mut conn, 29).unwrap();
    for scope in scopes() {
        conn.execute(
            "INSERT INTO sync_scope (scope_key, account, token, cursor) VALUES (?1, 'a', 1, 'c1')",
            [scope_key(&scope)],
        )
        .unwrap();
    }
    if let Some(version) = engine_wide {
        conn.execute(
            "INSERT INTO meta (key, value) VALUES ('normalizer_version', ?1)",
            [version],
        )
        .unwrap();
    }
    drop(conn);

    let clock = ManualClock::new("2026-01-01T00:00:00Z".parse().unwrap());
    let store = SqliteStore::open(&path, clock).unwrap();
    let mut kept = Vec::new();
    for scope in scopes() {
        let state = store.load_sync_state(scope.account().clone(), &scope).await;
        kept.push(state.unwrap().is_some());
    }
    let meta: i64 = Connection::open(&path)
        .unwrap()
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE name = 'meta'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(meta, 0, "the one number for every reader is gone");
    kept
}

/// Version 1 of every reader is what the last engine-wide version read. A reader raised since is
/// read again, and only that one.
#[tokio::test]
async fn a_store_at_the_last_engine_wide_version_reads_again_only_what_was_raised_since() {
    let expected: Vec<bool> = scopes().iter().map(|s| s.reader_version() == 1).collect();
    assert_eq!(kept_from(Some("23")).await, expected);
}

#[tokio::test]
async fn a_store_at_an_older_engine_wide_version_reads_everything_again() {
    assert_eq!(kept_from(Some("22")).await, [false, false]);
    assert_eq!(kept_from(None).await, [false, false]);
}
