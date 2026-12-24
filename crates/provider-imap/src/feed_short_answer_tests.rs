//! Answers that hold less than what was asked for: a search with no line, several, a garbled or an
//! endless one, a message the server names without its content, and a `FETCH` it cut off. A host
//! removes what a complete pass left out, so none of them may shorten one.

use engine_core::ids::ProviderKey;
use engine_provider::ListedAfter;

use super::*;

/// UIDs 1 and 2 arrived before the window, 3 and 4 in it.
const DATES: &str = "* 1 FETCH (UID 1 INTERNALDATE \"18-Mar-2025 10:00:00 +0000\")\r\n\
                     * 2 FETCH (UID 2 INTERNALDATE \"18-Mar-2025 10:00:00 +0000\")\r\n\
                     * 3 FETCH (UID 3 INTERNALDATE \"18-Mar-2026 10:00:00 +0000\")\r\n\
                     * 4 FETCH (UID 4 INTERNALDATE \"18-Mar-2026 10:00:00 +0000\")\r\n";
const FLAGS: &str = "* 3 FETCH (UID 3 FLAGS ())\r\n* 4 FETCH (UID 4 FLAGS ())\r\n";
const RECONCILED: &str = "v1000;n5;g1;m7;r";

/// The folder open, holding every UID below `uid_next`.
fn open(uid_next: u32) -> String {
    let exists = uid_next - 1;
    format!(
        "* {exists} EXISTS\r\n* OK [UIDVALIDITY 1000] v\r\n* OK [UIDNEXT {uid_next}] n\r\n\
         * OK [HIGHESTMODSEQ 7] m\r\n"
    )
}

/// `bodies` as the replies to one command each: a body that ends in its own completion (`%tag …`)
/// keeps it, and any other is `OK`.
fn replies(bodies: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    for (index, body) in bodies.iter().enumerate() {
        let tag = format!("a{}", index + 1);
        out.push(if body.contains("%tag ") {
            body.replace("%tag ", &format!("{tag} "))
        } else {
            done(&tag, body)
        });
    }
    out
}

struct Read {
    items: Vec<FeedItem>,
    failure: Option<PassFailure>,
    sent: String,
}

impl Read {
    fn outcome(&self) -> &PassOutcome {
        match self.items.last() {
            Some(FeedItem::End(outcome)) => outcome,
            last => panic!("no end: {last:?}, {:?}\n{}", self.failure, self.sent),
        }
    }

    fn uids<'a>(&'a self, of: impl Fn(&'a FeedChanges) -> Vec<&'a ProviderKey>) -> Vec<u32> {
        let changes = self.items.iter().filter_map(|item| match item {
            FeedItem::Changes(_, changes) => Some(changes),
            _ => None,
        });
        let mut uids: Vec<u32> = changes
            .flat_map(of)
            .map(|key| {
                let (_, uid) = key.as_str().split_once(":u").unwrap();
                uid.split_once('@').unwrap().0.parse().unwrap()
            })
            .collect();
        uids.sort_unstable();
        uids
    }

    fn present(&self) -> Vec<u32> {
        self.uids(|changes| changes.present.iter().collect())
    }

    /// The failure of a pass that ended nothing and wrote no cursor of a folder read whole.
    fn refused(self) -> PassFailure {
        let whole = self.items.iter().any(|item| match item {
            FeedItem::Checkpoint(at) => at.state().as_str().ends_with(";r"),
            FeedItem::End(_) => true,
            FeedItem::Changes(..) => false,
        });
        assert!(!whole, "{:?}", self.items);
        self.failure.expect("a failure")
    }
}

async fn read(
    capabilities: &[&str],
    from: Option<&str>,
    window: SyncWindow,
    bodies: &[&str],
) -> Read {
    let (provider, recorded) = provider(capabilities, &replies(bodies)).await;
    let from = from.map(checkpoint);
    let feed = provider.folder_feed(&account());
    let (items, failure) = items(&feed, from.as_ref(), window).await;
    Read {
        items,
        failure,
        sent: written(&recorded),
    }
}

fn this_year() -> SyncWindow {
    SyncWindow::since(CalendarDate::new(2026, 1, 1).unwrap())
}

/// Every pass that ends `Complete` on a search: a first sync, a snapshot after a renumbering, a
/// delta without QRESYNC, and the listing of a folder never reconciled.
#[tokio::test]
async fn a_window_search_not_answered_whole_is_decided_by_each_messages_date() {
    let open = open(5);
    let content = [whole(3), whole(4)].concat();
    let paths = [
        (QRESYNC, None, content.as_str()),
        (QRESYNC, Some("v999;n5;g1;m7;r"), content.as_str()),
        (WITHOUT[1], Some(RECONCILED), FLAGS),
        (QRESYNC, Some("v1000;n5;g1;m7"), ""),
    ];
    let answers = [
        ("missing", "", true),
        ("another line", "* 4 EXISTS\r\n", true),
        ("garbled", "* SEARCH 3 4x\r\n", true),
        (
            "garbled range",
            "* ESEARCH (TAG \"t\") UID ALL 3:x\r\n",
            true,
        ),
        ("no set", "* ESEARCH (TAG \"t\") UID ALL\r\n", true),
        (
            "endless",
            "* ESEARCH (TAG \"t\") UID ALL 1:4294967295\r\n",
            true,
        ),
        ("split", "* SEARCH 4\r\n* SEARCH 3\r\n", false),
        (
            "split in two forms",
            "* ESEARCH (TAG \"t\") UID ALL 3\r\n* SEARCH 4\r\n",
            false,
        ),
        ("with a mod-sequence", "* SEARCH 3 4 (MODSEQ 9)\r\n", false),
    ];
    for (capabilities, from, after) in paths {
        for (name, answer, by_date) in answers {
            let mut bodies = vec![open.as_str()];
            bodies.push(answer);
            // What is outside the window is asked for where the answer has nothing unreadable.
            bodies.extend((!by_date || !answer.contains("SEARCH")).then_some("* SEARCH 1 2\r\n"));
            bodies.extend(by_date.then_some(DATES));
            bodies.push(after);
            bodies.push(&open);
            let read = read(capabilities, from, this_year(), &bodies).await;
            assert!(
                matches!(read.outcome(), PassOutcome::Complete { .. }),
                "{name} from {from:?}: {:?}",
                read.outcome()
            );
            assert_eq!(
                read.present(),
                [3, 4],
                "{name} from {from:?}: {}",
                read.sent
            );
            assert_eq!(
                read.sent.contains("(UID INTERNALDATE)"),
                by_date,
                "{name} from {from:?}: {}",
                read.sent
            );
        }
    }
}

/// A server may say nothing of a search that found nothing, and an empty folder is no reason to
/// read further.
#[tokio::test]
async fn an_unanswered_search_of_an_empty_folder_is_an_empty_one() {
    let empty = open(5).replace("4 EXISTS", "0 EXISTS");
    let read = read(
        WITHOUT[1],
        Some(RECONCILED),
        this_year(),
        &[&empty, "", &empty],
    )
    .await;
    assert!(matches!(read.outcome(), PassOutcome::Complete { .. }));
    assert_eq!(read.present(), [] as [u32; 0]);
    assert!(!read.sent.contains("FETCH"), "{}", read.sent);
}

/// RFC 9738 §3.1: a server that reads only part of a set says so on the completion, or in an
/// untagged `NO` where the completion has another code to carry.
#[tokio::test]
async fn a_fetch_the_server_cut_off_ends_no_pass() {
    // UIDs 1 to 3 are long gone.
    let open = open(5).replace("4 EXISTS", "1 EXISTS");
    let content = whole(4);
    let flags = "* 4 FETCH (UID 4 FLAGS ())\r\n";
    let listed = "* SEARCH 4\r\n";
    // Each pass with the replies it needs after the one that is cut.
    let afresh = [listed, "", &open];
    let cases: [(&[&str], _, &str, &[&str]); 4] = [
        (QRESYNC, None, &content, &afresh),
        (QRESYNC, Some("v999;n5;g1;m7;r"), &content, &afresh),
        (WITHOUT[1], Some(RECONCILED), flags, &["", listed, &open]),
        (QRESYNC, Some(RECONCILED), flags, &[&open]),
    ];
    for (capabilities, from, answer, rest) in cases {
        for cut in [
            None,
            Some("%tag OK [MESSAGELIMIT 1 4] partial\r\n"),
            Some("* NO [MESSAGELIMIT 1 4] partial\r\n%tag OK [EXPUNGEISSUED] done\r\n"),
        ] {
            let answer = [answer, cut.unwrap_or_default()].concat();
            let mut bodies = vec![open.as_str(), &answer];
            bodies.extend(rest);
            let read = read(capabilities, from, SyncWindow::full(), &bodies).await;
            if cut.is_none() {
                // The same replies end the pass when nothing says one was cut.
                read.outcome();
                continue;
            }
            assert!(
                matches!(read.refused(), PassFailure::Failed(_)),
                "{from:?} {cut:?}"
            );
        }
    }
}

/// Without a `UIDNEXT` the extent of the folder is its highest UID, and a search answered with as
/// many matches as the limit is as doubtful as with one.
#[tokio::test]
async fn a_search_at_the_limit_is_doubted_without_a_uidnext_too() {
    let open = open(5).replace("* OK [UIDNEXT 5] n\r\n", "");
    let dates: Vec<&str> = DATES.split_inclusive("\r\n").collect();
    let read = read(
        &["MESSAGELIMIT=1"],
        None,
        this_year(),
        &[
            &open,
            "* 4 FETCH (UID 4 RFC822.SIZE 9)\r\n",
            "* SEARCH 4\r\n",
            dates[0],
            dates[1],
            dates[2],
            dates[3],
            &open,
            "* 4 FETCH (UID 4 RFC822.SIZE 9)\r\n",
            &whole(4),
            &whole(3),
            &open,
        ],
    )
    .await;
    assert!(matches!(read.outcome(), PassOutcome::Complete { .. }));
    assert_eq!(read.present(), [3, 4]);
}

/// A folder restored from a backup, or a server that computes `UIDNEXT` from the highest UID after
/// the newest message was expunged: the two look the same. The folder is read afresh, in parts
/// that each checkpoint, so a connection that cannot last a whole one still gets there.
#[tokio::test]
async fn a_uidnext_that_went_back_is_a_backfill_that_can_be_resumed() {
    let open = open(4);
    let newer = [whole(2), whole(3)].concat();
    for capabilities in [QRESYNC, WITHOUT[0], WITHOUT[1]] {
        let read_whole = read(
            capabilities,
            Some(RECONCILED),
            SyncWindow::full(),
            &[&open, &newer, &whole(1), &open],
        )
        .await;
        assert_eq!(read_whole.outcome(), &complete("v1000;n4;g1;m7;r", true));
        assert_eq!(read_whole.present(), [1, 2, 3]);

        let cut = read(
            capabilities,
            Some(RECONCILED),
            SyncWindow::full(),
            &[&open, &newer],
        )
        .await;
        let Some(FeedItem::Checkpoint(at)) = cut.items.last() else {
            panic!("{:?}", cut.items);
        };
        assert_eq!(at.state().as_str(), "v1000;n4;g1;m7;x;b2");
        let rest = read(
            capabilities,
            Some(at.state().as_str()),
            SyncWindow::full(),
            &[&open, &whole(1)],
        )
        .await;
        assert!(
            matches!(
                rest.outcome(),
                PassOutcome::Listed {
                    after: ListedAfter::LostCheckpoint,
                    ..
                }
            ),
            "{:?}",
            rest.outcome()
        );
    }
}

/// The pass has read everything and has only its numbering left to check.
#[tokio::test]
async fn a_pass_whose_last_check_is_refused_or_cut_ends_nothing() {
    let open = open(5);
    for check in [
        "%tag NO [NONEXISTENT] no such mailbox\r\n",
        "* 4 EXISTS\r\n* OK [UIDVALIDITY 1000] v\r\n%tag ",
        "* BYE going away\r\n%tag ",
    ] {
        let newer = [whole(3), whole(4)].concat();
        for (from, answer) in [(None, newer), (Some(RECONCILED), String::new())] {
            let mut bodies = vec![open.as_str(), &answer];
            let older = [whole(1), whole(2)].concat();
            bodies.extend(from.is_none().then_some(older.as_str()));
            bodies.push(check);
            let read = read(QRESYNC, from, SyncWindow::full(), &bodies).await;
            assert!(read.sent.contains("EXAMINE"), "{}", read.sent);
            assert!(
                matches!(read.refused(), PassFailure::Failed(_)),
                "{from:?} {check}"
            );
        }
    }
}
