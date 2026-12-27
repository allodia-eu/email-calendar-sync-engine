//! A cursor an earlier engine stored still reads: one this adapter cannot read makes the folder
//! start over (`store-sqlite/tests/fixtures/README.md`).

use engine_core::{
    ids::{AccountId, MailboxId},
    sync::{MailboxWindows, StampedCursor, SyncScope, SyncState, SyncWindow},
};
use engine_provider::{Checkpoint, FeedItem, FeedTuning, MailFeed, PassOutcome};

use crate::{
    ImapProvider,
    cursor::MailboxCursor,
    mock_folder::{Folder, INSIDE, serve},
};

/// Every folder's cursor an earlier engine stored, with the folder's name, as this adapter is
/// handed it: without the depth the sync layer stamps on it.
fn recorded() -> Vec<(String, SyncState)> {
    include_str!("../../store-sqlite/tests/fixtures/stored_scopes.jsonl")
        .lines()
        .filter_map(|line| {
            let row: serde_json::Value = serde_json::from_str(line).expect("a row");
            let key = row["scope_key"].as_str().expect("a scope key");
            let SyncScope::ImapMailbox { mailbox, .. } = serde_json::from_str(key).ok()? else {
                return None;
            };
            let stored = SyncState::new(row["cursor"].as_str().expect("a cursor"));
            let cursor = StampedCursor::parse(stored).into_cursor();
            Some((mailbox.as_str().to_owned(), cursor))
        })
        .collect()
}

/// The cursor recorded for `folder`.
fn cursor_of(folder: &str) -> SyncState {
    let mut rows = recorded().into_iter();
    rows.find(|(name, _)| name == folder).expect("recorded").1
}

/// What it reads as.
fn read(folder: &str) -> MailboxCursor {
    MailboxCursor::current(&cursor_of(folder)).expect("read, and of the current version")
}

#[test]
#[allow(
    clippy::cognitive_complexity,
    reason = "a flat list of assertions on recorded cursors; the count comes from the macros, not \
              from branching"
)]
fn the_recorded_folder_cursors_are_continued() {
    for (folder, cursor) in recorded() {
        assert!(MailboxCursor::current(&cursor).is_some(), "{folder}");
    }
    let done = read("INBOX");
    let descending = read("Projets/Été \"2026\"\\Überblick");
    let (restarted, no_modseq) = (read("Restarted"), read("Restarted/No modseq"));
    assert_eq!((done.uid_validity, done.uid_next), (1_782_900_000, 4392));
    assert_eq!(done.highest_modseq, Some(715_194_045_007));
    assert!(done.backfill_low.is_none());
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
    let widening = read("Widening");
    assert_eq!((widening.uid_next, widening.band_low), (4392, Some(120)));
    assert!(widening.backfill_low.is_none());
    // Nothing of version 1 was counted, so each of these folders is listed before its `;r` holds.
    for cursor in [done, descending, restarted, no_modseq, widening] {
        assert!(cursor.version == 1 && !cursor.reconciled);
    }

    let (counted, descending) = (read("Counted"), read("Counted/Descending"));
    let (uncounted, missed) = (read("Uncounted"), read("Uncounted/Missed"));
    assert!(counted.reconciled && counted.backfill_low.is_none());
    assert_eq!(descending.backfill_low, Some(450));
    assert!(missed.lost && missed.backfill_low.is_none());
    for cursor in [descending, uncounted, missed] {
        assert!(!cursor.reconciled);
    }
    let (widening, restarted) = (read("Counted/Widening"), read("Counted/Restarted"));
    assert!(widening.reconciled && widening.band_low == Some(120));
    assert!(!restarted.reconciled && restarted.lost && restarted.backfill_low == Some(450));
    let no_modseq = read("Counted/No modseq");
    assert!(no_modseq.reconciled && no_modseq.highest_modseq.is_none());
    assert_eq!((no_modseq.uid_next, no_modseq.version), (900, 2));
    for (cursor, next) in [
        (widening, 4392),
        (restarted, 900),
        (counted, 4392),
        (descending, 900),
        (uncounted, 4392),
        (missed, 4392),
    ] {
        assert_eq!(cursor.version, 2);
        assert_eq!(cursor.uid_next, next);
        assert_eq!(cursor.highest_modseq, Some(715_194_045_007));
    }
}

/// A build of version 1 took any cursor of version 1 or later for one it could continue, `;r` and
/// all, so it goes on from these. What a pass of it then writes is a version 1 cursor, whose `;r`
/// this build does not take for a count. A widening of it hands back the cursor it was given,
/// version and all: the `;r` there is the one this build counted, from the mod-sequence it was
/// counted at.
#[test]
fn a_build_of_version_1_goes_on_from_a_cursor_of_version_2_and_is_checked_after() {
    for folder in [
        "Counted",
        "Counted/Descending",
        "Uncounted",
        "Uncounted/Missed",
        "Counted/Widening",
        "Counted/Restarted",
        "Counted/No modseq",
    ] {
        let cursor = MailboxCursor::decode(&cursor_of(folder)).expect("every part of it is known");
        assert!(cursor.version >= 1, "{folder}");
    }
    let written = SyncState::new("v1782900005;n4400;g1;m715194045010;r");
    let back = MailboxCursor::current(&written).expect("its position holds");
    assert!(!back.reconciled && back.uid_next == 4400);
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
    for (folder, marked) in [
        ("INBOX", false),
        ("Projets/Été \"2026\"\\Überblick", false),
        ("Restarted", true),
        ("Restarted/No modseq", true),
    ] {
        assert_eq!(read(folder).lost, marked, "{folder}");
        let before = read_before_the_mark(cursor_of(folder).as_str());
        assert_eq!(before.is_none(), marked, "{folder}");
    }
}

/// Each recorded cursor as the checkpoint of a pass over its folder, still at its numbering: it is
/// accepted, and the pass ends as the table of [`crate::feed`] says for what the cursor holds.
/// `Counted/No modseq` is read afresh, having no mod-sequence to ask a QRESYNC session from; the
/// others are continued. A folder started over ends as a listing does, so what was asked tells
/// the two apart.
#[tokio::test]
async fn the_folder_feed_accepts_every_recorded_cursor_and_reads_only_one_folder_afresh() {
    let account = AccountId::try_from("imap").unwrap();
    let recorded = recorded();
    assert_eq!(recorded.len(), 12);
    for (name, state) in recorded {
        let cursor = read(&name);
        let mut folder = Folder::of(0);
        (folder.uid_validity, folder.uid_next) = (cursor.uid_validity, Some(cursor.uid_next));
        folder.modseq = 715_194_045_007;
        folder.messages = [100, 300, 449, 450, 899].map(|uid| (uid, INSIDE)).into();
        let (connection, sent) = serve(&["QRESYNC"], folder, Box::new(|_, _| None)).await;
        let mailbox = MailboxId::try_from(name.as_str()).unwrap();
        let provider = ImapProvider::with_connection(connection, mailbox);
        let feed = provider.folder_feed(&account);
        let scope = feed.scopes().remove(0);
        let from = Checkpoint::new(scope.clone(), state);
        let tuning = FeedTuning {
            fetch_batch: 500,
            chunk_size: 0,
        };
        let window = MailboxWindows::new(SyncWindow::full());
        let mut pass = feed.pass(&scope, Some(&from), window, tuning);
        let end = loop {
            let item = pass.next().await;
            if let FeedItem::End(end) = item.unwrap_or_else(|e| panic!("{name}: {e:?}")) {
                break end;
            }
        };
        let documented = match name.as_str() {
            "Counted" | "Counted/Widening" => matches!(end, PassOutcome::Exhausted { .. }),
            _ if cursor.backfill_low.is_some() => matches!(end, PassOutcome::Listed { .. }),
            _ => matches!(end, PassOutcome::Complete { fell_back, .. } if fell_back),
        };
        assert!(documented, "{name}: {end:?}");
        // A resumed backfill asks for no changes, and its `Listed` is no fresh start's ending.
        if cursor.backfill_low.is_none() {
            let sent = sent.lock().unwrap();
            let continued = sent.contains("(CHANGEDSINCE 715194045007 ");
            assert_eq!(continued, name != "Counted/No modseq", "{name}: {sent}");
        }
    }
}
