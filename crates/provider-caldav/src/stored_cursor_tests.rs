//! A cursor an earlier engine stored still reads: one this adapter cannot read makes the
//! collection start over (`store-sqlite/tests/fixtures/README.md`).

use engine_core::sync::{SyncScope, SyncState};

use crate::{ctag_sync::is_ctag_cursor, epoch::Continuation};

/// The cursors recorded for the scopes `reads` picks, as an earlier engine stored them.
fn recorded(reads: impl Fn(&SyncScope) -> bool) -> Vec<SyncState> {
    include_str!("../../store-sqlite/tests/fixtures/stored_scopes.jsonl")
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("a row"))
        .filter(|row| {
            let key = row["scope_key"].as_str().expect("a scope key");
            reads(&serde_json::from_str(key).expect("a scope"))
        })
        .map(|row| SyncState::new(row["cursor"].as_str().expect("a cursor")))
        .collect()
}

#[test]
fn the_recorded_collection_cursors_are_continued() {
    let cursors = recorded(|scope| {
        matches!(
            scope,
            SyncScope::DavCollection { .. } | SyncScope::CardDavAddressBook { .. }
        )
    });
    let inner: Vec<_> = cursors
        .iter()
        .map(|cursor| Continuation::of(Some(cursor)).inner)
        .collect();
    let want = [
        "urn:stalwart:davsync:17",
        "urn:stalwart:davsync:16",
        "ctag:\"3145\"",
    ];
    assert_eq!(inner, want.map(|token| Some(SyncState::new(token))));
    let by_ctag: Vec<_> = inner.iter().map(|c| is_ctag_cursor(c.as_ref())).collect();
    assert_eq!(by_ctag, [false, false, true]);
}
