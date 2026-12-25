//! A pass over a server that leaves something out under a plain `OK`: a row, a page's last, a
//! `UIDNEXT`, a result line. What the server still holds is present, or the pass ends nothing.

use engine_core::error::FailureClass;
use engine_provider::ListedAfter;
use futures_util::StreamExt;

use super::*;
use crate::mock_folder::{BEFORE, Folder, Quirk, serve};

const RECONCILED: &str = "v1000;n5;g2;m7;r";
/// Nothing bent.
fn as_it_is() -> Quirk {
    Box::new(|_, _| None)
}

fn this_year() -> SyncWindow {
    SyncWindow::since(CalendarDate::new(2026, 1, 1).unwrap())
}

#[derive(Debug)]
struct Read {
    items: Vec<FeedItem>,
    failure: Option<PassFailure>,
    sent: String,
}

fn uid(key: &str) -> u32 {
    let (_, uid) = key.split_once(":u").unwrap();
    uid.split_once('@').unwrap().0.parse().unwrap()
}

impl Read {
    fn changes(&self) -> impl Iterator<Item = &FeedChanges> {
        self.items.iter().filter_map(|item| match item {
            FeedItem::Changes(_, changes) => Some(changes),
            _ => None,
        })
    }

    fn uids(&self, of: impl Fn(&FeedChanges) -> Vec<u32>) -> Vec<u32> {
        let mut uids: Vec<u32> = self.changes().flat_map(of).collect();
        uids.sort_unstable();
        uids
    }

    fn present(&self) -> Vec<u32> {
        self.uids(|c| c.present.iter().map(|key| uid(key.as_str())).collect())
    }

    fn unreadable(&self) -> Vec<u32> {
        self.uids(|c| c.unreadable.iter().map(|key| uid(key.as_str())).collect())
    }

    fn changed(&self) -> Vec<u32> {
        self.uids(|c| c.changed.iter().map(|m| uid(m.id.as_str())).collect())
    }

    /// The outcome of a pass that ended.
    fn outcome(&self) -> &PassOutcome {
        match self.items.last() {
            Some(FeedItem::End(outcome)) => outcome,
            _ => panic!("{:?} {self:?}", self.failure),
        }
    }

    #[track_caller]
    fn completes_with(&self, present: &[u32]) {
        assert!(matches!(self.outcome(), PassOutcome::Complete { .. }));
        assert_eq!(self.present(), present, "{}", self.sent);
    }

    /// An end that says it does not know which messages there are, so that no reader removes one.
    #[track_caller]
    fn ends_unproven(&self) {
        let PassOutcome::Listed { at, .. } = self.outcome() else {
            panic!("{self:?}");
        };
        for item in &self.items {
            if let FeedItem::Checkpoint(at) = item {
                assert!(!at.state().as_str().ends_with(";r"), "{self:?}");
            }
        }
        assert!(!at.state().as_str().ends_with(";r"), "{self:?}");
        assert_eq!(self.present(), [] as [u32; 0], "{}", self.sent);
        assert!(self.changes().all(|changes| changes.removed.is_empty()));
    }

    fn asked(&self, command: &str) -> usize {
        self.sent.matches(command).count()
    }
}

async fn read(
    capabilities: &[&str],
    from: Option<&str>,
    window: SyncWindow,
    folder: Folder,
    quirk: Quirk,
) -> Read {
    let (conn, sent) = serve(capabilities, folder, quirk).await;
    let provider = ImapProvider::with_connection(conn, inbox());
    let feed = provider.folder_feed(&account());
    let from = from.map(checkpoint);
    let (items, failure) = items(&feed, from.as_ref(), window).await;
    let sent = sent.lock().unwrap().clone();
    Read {
        items,
        failure,
        sent,
    }
}

const YAHOO: &[&str] = &["MESSAGELIMIT=3", "PARTIAL"];

/// Yahoo's search: the newest matches up to its limit, and nothing to say there were more.
fn cut_search(command: &str, folder: &Folder) -> Option<String> {
    let found = folder.search(command.strip_prefix("UID SEARCH ")?);
    let newest = &found[found.len().saturating_sub(3)..];
    let line: Vec<String> = newest.iter().map(u32::to_string).collect();
    Some(format!("* SEARCH {}\r\n", line.join(" ")))
}

fn date(uid: u32) -> String {
    format!("* {uid} FETCH (UID {uid} INTERNALDATE \"18-Mar-2026 10:00:00 +0000\")\r\n")
}

/// Another client expunges UID 2 as the first page of dates is read, so the page is one short.
#[tokio::test]
async fn a_short_page_of_dates_is_not_the_last() {
    let quirk: Quirk = Box::new(|command, folder| {
        if command.contains("1:* (UID INTERNALDATE)") && folder.messages.remove(&2).is_some() {
            return Some([date(1), date(3)].concat());
        }
        cut_search(command, folder)
    });
    let read = read(YAHOO, None, this_year(), Folder::of(9), quirk).await;
    read.completes_with(&[1, 3, 4, 5, 6, 7, 8, 9]);
}

/// The server mentions UID 8, which another client flagged, along with a full first page.
#[tokio::test]
async fn a_message_mentioned_beside_a_page_of_dates_does_not_move_the_next_page() {
    for mentioned in ["* 8 FETCH (UID 8 FLAGS (\\Seen))\r\n".to_owned(), date(8)] {
        let quirk: Quirk = Box::new(move |command, folder| {
            if command.contains("1:* (UID INTERNALDATE)") {
                return Some(
                    [&date(1), &mentioned, &date(2), &date(3)]
                        .map(String::as_str)
                        .concat(),
                );
            }
            cut_search(command, folder)
        });
        let read = read(YAHOO, None, this_year(), Folder::of(9), quirk).await;
        read.completes_with(&[1, 2, 3, 4, 5, 6, 7, 8, 9]);
    }
}

/// The server holds UID 5 and never gives its date: which messages it holds is then unknown.
#[tokio::test]
async fn dates_that_stay_short_of_the_folder_prove_no_pass() {
    for capabilities in SHORT {
        for from in [None, Some(RECONCILED)] {
            let quirk: Quirk =
                Box::new(move |command, folder| short(capabilities, command, folder));
            let read = read(capabilities, from, this_year(), Folder::of(9), quirk).await;
            read.ends_unproven();
        }
    }
}

/// The sessions [`short`] is for.
const SHORT: [&[&str]; 3] = [YAHOO, &["MESSAGELIMIT=3"], WITHOUT[1]];

/// Dates without UID 5's, and no search that would name it: one cut at a limit, or no line.
fn short(capabilities: &[&str], command: &str, folder: &Folder) -> Option<String> {
    if command.contains("INTERNALDATE)") {
        let mut without = folder.clone();
        without.messages.remove(&5);
        return Some(without.fetch(command.strip_prefix("UID FETCH ")?));
    }
    if capabilities == WITHOUT[1] {
        return command.starts_with("UID SEARCH").then(String::new);
    }
    cut_search(command, folder)
}

/// The newest message was expunged just then, or cannot be read, so `UID FETCH *` names none, or
/// names only one the server mentions of itself. Neither is the extent of the folder, which a
/// search then gives; and where none comes either, nobody knows it.
#[tokio::test]
async fn a_folder_that_names_no_highest_message_is_not_an_empty_one() {
    let mut folder = Folder::of(4);
    folder.uid_next = None;
    for answer in ["", "* 1 FETCH (UID 1 FLAGS (\\Seen))\r\n"] {
        for (from, window) in [
            (None, SyncWindow::full()),
            (Some("v999;n5;g2;m7;r"), SyncWindow::full()),
            (None, this_year()),
            (Some(RECONCILED), SyncWindow::full()),
        ] {
            for searchable in [true, false] {
                let quirk: Quirk = Box::new(move |command, _| {
                    if command.starts_with("UID FETCH * ") {
                        return Some(answer.to_owned());
                    }
                    (!searchable && command.starts_with("UID SEARCH")).then(String::new)
                });
                let read = read(WITHOUT[1], from, window, folder.clone(), quirk).await;
                if searchable {
                    read.completes_with(&[1, 2, 3, 4]);
                } else {
                    read.ends_unproven();
                }
            }
        }
    }
    // Named, it is read; and a `1` beside messages is no UIDNEXT.
    for stated in [None, Some(1)] {
        folder.uid_next = stated;
        let window = SyncWindow::full();
        read(WITHOUT[1], None, window, folder.clone(), as_it_is())
            .await
            .completes_with(&[1, 2, 3, 4]);
        // And no value that went back, so what is held is not read again.
        let from = Some(RECONCILED);
        let resync = read(WITHOUT[1], from, window, folder.clone(), as_it_is()).await;
        resync.completes_with(&[1, 2, 3, 4]);
        assert_eq!(resync.changed(), [] as [u32; 0], "{}", resync.sent);
    }
}

/// No `EXISTS` line is no word that the folder is empty, and nothing to count a listing against.
#[tokio::test]
async fn a_folder_that_states_no_count_is_not_an_empty_one() {
    let mut folder = Folder::of(4);
    folder.messages.insert(1, BEFORE);
    folder.states_exists = false;
    let quirk: Quirk = Box::new(|command, _| command.contains("SINCE").then(String::new));
    let read = read(WITHOUT[1], Some(RECONCILED), this_year(), folder, quirk).await;
    read.ends_unproven();
}

/// A folder with holes is asked once which messages it has, and one without never.
#[tokio::test]
async fn a_first_sync_lists_a_folder_once_and_only_when_a_uid_is_missing() {
    let window = SyncWindow::full();
    let mut folder = Folder::of(12);
    let gapless = read(WITHOUT[1], None, window, folder.clone(), as_it_is()).await;
    gapless.completes_with(&(1..=12).collect::<Vec<_>>());
    assert_eq!(gapless.asked("UID SEARCH"), 0, "{}", gapless.sent);

    folder.messages.retain(|uid, _| uid % 3 == 0);
    let gaps = read(WITHOUT[1], None, window, folder, as_it_is()).await;
    gaps.completes_with(&[3, 6, 9, 12]);
    assert_eq!(gaps.asked("UID SEARCH ALL"), 1, "{}", gaps.sent);
}

/// A resumed first sync finds `UIDNEXT` lower again: the newest message went, on a server that
/// computes the value. What it read stays read.
#[tokio::test]
async fn a_uidnext_that_goes_back_while_resuming_keeps_what_was_read() {
    let folder = Folder::of(6);
    for (from, low) in [
        ("v1000;n9;g2;m7;x;b5", "UID FETCH 3:4 "),
        // Below what is left to read, so it goes on from there.
        ("v1000;n11;g2;m7;x;b9", "UID FETCH 5:6 "),
    ] {
        let window = SyncWindow::full();
        let resumed = read(WITHOUT[1], Some(from), window, folder.clone(), as_it_is()).await;
        assert!(
            matches!(
                resumed.outcome(),
                PassOutcome::Listed {
                    after: ListedAfter::LostCheckpoint,
                    ..
                }
            ),
            "{resumed:?}"
        );
        let first = resumed.sent.lines().find(|line| line.contains("FETCH"));
        assert!(first.unwrap().contains(low), "{from}: {}", resumed.sent);
        // From the lower UIDNEXT, so a UID handed out again is fetched by the pass after it.
        let checkpoints = resumed.items.iter().filter_map(|item| match item {
            FeedItem::Checkpoint(at) => Some(at.state().as_str()),
            _ => None,
        });
        assert!(
            checkpoints
                .into_iter()
                .all(|at| at.starts_with("v1000;n7;"))
        );
    }

    // A HIGHESTMODSEQ that went back too is a mailbox restored: nothing read is kept.
    let from = Some("v1000;n9;g2;m8;x;b5");
    let restored = read(WITHOUT[0], from, SyncWindow::full(), folder, as_it_is()).await;
    restored.completes_with(&[1, 2, 3, 4, 5, 6]);
}

/// A server that says nothing of a search without a match. The opposite search settles it, and no
/// date is read.
#[tokio::test]
async fn an_empty_window_of_a_server_that_omits_the_line_reads_no_dates() {
    let mut folder = Folder::of(4);
    for uid in 1..=4 {
        folder.messages.insert(uid, BEFORE);
    }
    for from in [None, Some(RECONCILED), Some("v999;n5;g2;r")] {
        let quirk: Quirk = Box::new(|command, folder| {
            let criteria = command.strip_prefix("UID SEARCH ")?;
            folder.search(criteria).is_empty().then(String::new)
        });
        let read = read(WITHOUT[1], from, this_year(), folder.clone(), quirk).await;
        read.completes_with(&[]);
        assert_eq!(read.asked("INTERNALDATE"), 0, "{}", read.sent);
        assert_eq!(read.asked("UID SEARCH"), 2, "{}", read.sent);
    }
}

/// Where neither search gets a line the dates decide, read once in a pass of many groups.
#[tokio::test]
async fn dates_are_read_once_in_a_pass() {
    let mut folder = Folder::of(12);
    folder.messages.insert(1, BEFORE);
    for from in [None, Some("v999;n5;g2;r")] {
        let quirk: Quirk =
            Box::new(|command, _| command.starts_with("UID SEARCH").then(String::new));
        let read = read(WITHOUT[1], from, this_year(), folder.clone(), quirk).await;
        read.completes_with(&(2..=12).collect::<Vec<_>>());
        assert_eq!(read.asked("(UID INTERNALDATE)"), 1, "{}", read.sent);
    }
}

/// A `CHANGEDSINCE` row nobody can place is a change nothing else would tell of, so the pass reads
/// the flags of every message instead.
#[tokio::test]
async fn a_change_without_a_uid_is_found_by_reading_every_flag() {
    let quirk: Quirk = Box::new(|command, _| {
        command
            .contains("CHANGEDSINCE")
            .then(|| "* 3 FETCH (FLAGS (\\Seen) MODSEQ (9))\r\n".to_owned())
    });
    let from = Some("v1000;n5;g2;m6;r");
    let read = read(QRESYNC, from, SyncWindow::full(), Folder::of(4), quirk).await;
    read.completes_with(&[1, 2, 3, 4]);
    let patched = read.uids(|c| c.patched.iter().map(|p| uid(p.key.as_str())).collect());
    assert_eq!(patched, [1, 2, 3, 4], "{}", read.sent);
    assert_eq!(read.asked("CHANGEDSINCE"), 1, "{}", read.sent);
}

/// A message filed while the arrivals are read is the next delta's: this one stores no cursor past
/// it, so it neither stores it nor calls the folder read without it.
#[tokio::test]
async fn a_delta_ends_below_the_uidnext_it_records() {
    for from in ["v1000;n3;g2;m6;r", "v1000;n3;g2;m6"] {
        let quirk: Quirk = Box::new(|command, folder| {
            if command.contains("CHANGEDSINCE") {
                folder.messages.insert(5, crate::mock_folder::INSIDE);
            }
            None
        });
        let window = SyncWindow::full();
        let read = read(QRESYNC, Some(from), window, Folder::of(4), quirk).await;
        read.outcome();
        assert_eq!(read.changed(), [3, 4], "{}", read.sent);
    }
}

#[path = "feed_unread_tests.rs"]
mod unread;

#[path = "feed_garbled_tests.rs"]
mod garbled;

#[path = "feed_stream_tests.rs"]
mod stream;

#[path = "feed_count_tests.rs"]
mod count;

#[path = "feed_refused_tests.rs"]
mod refused;

#[path = "feed_undated_tests.rs"]
mod undated;

#[path = "feed_recount_tests.rs"]
mod recount;
