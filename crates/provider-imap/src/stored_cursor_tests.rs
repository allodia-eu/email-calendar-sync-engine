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
    let [done, descending, restarted, no_modseq] = &cursors[..] else {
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
    assert!(!done.lost && !descending.lost);
    for (cursor, modseq) in [(restarted, Some(715_194_045_007)), (no_modseq, None)] {
        assert_eq!((cursor.uid_next, cursor.highest_modseq), (900, modseq));
        assert!(cursor.lost && cursor.backfill_low == Some(450));
    }
}

/// A build from before a backfill could be marked took `;b`, then `;r`, off the end, and read what
/// was left after `;m`, or after `;g` where there was none, as a number. It must read a marked
/// cursor as none, and start the folder over, and never as one that lost nothing.
#[test]
fn a_build_that_knows_no_mark_starts_a_marked_backfill_over() {
    let read_before_the_mark = |cursor: &str| {
        let rest = cursor.split_once(";b").map_or(cursor, |(head, _low)| head);
        let rest = rest.strip_suffix(";r").unwrap_or(rest);
        let (rest, modseq) = match rest.split_once(";m") {
            Some((head, modseq)) => (head, Some(modseq)),
            None => (rest, None),
        };
        let (_, version) = rest.split_once(";g")?;
        let modseq_reads = modseq.is_none_or(|modseq| modseq.parse::<u64>().is_ok());
        (modseq_reads && version.parse::<u32>().is_ok()).then_some(())
    };
    let mut marked = 0;
    for cursor in recorded(|scope| matches!(scope, SyncScope::ImapMailbox { .. })) {
        let lost = MailboxCursor::current(&cursor).expect("read").lost;
        let before = read_before_the_mark(cursor.as_str());
        assert_eq!(before.is_none(), lost, "{cursor:?}");
        marked += usize::from(lost);
    }
    assert_eq!(marked, 2);
}
