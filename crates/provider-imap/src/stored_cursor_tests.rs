//! A cursor an earlier engine stored still reads: one this adapter cannot read makes the folder
//! start over (`store-sqlite/tests/fixtures/README.md`).

use engine_core::sync::{SyncScope, SyncState};

use crate::cursor::MailboxCursor;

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
fn the_recorded_folder_cursors_are_continued() {
    let cursors: Vec<_> = recorded(|scope| matches!(scope, SyncScope::ImapMailbox { .. }))
        .iter()
        .map(|state| MailboxCursor::current(state).expect("read, and of the current version"))
        .collect();
    let [done, descending] = &cursors[..] else {
        panic!("{cursors:?}");
    };
    assert_eq!((done.uid_validity, done.uid_next), (1_782_900_000, 4392));
    assert_eq!(done.highest_modseq, Some(715_194_045_007));
    assert!(done.reconciled && done.backfill_low.is_none());
    assert_eq!(
        (descending.uid_validity, descending.uid_next),
        (1_782_900_001, 900)
    );
    assert!(!descending.reconciled);
    assert_eq!(descending.backfill_low, Some(450));
}
