//! How each kind of session's passes end, and that nothing which stopped early ends like one that
//! did not. The servers are scripted; `tests/live_account_feed.rs` asks real ones.

use core::fmt::Write as _;

use engine_core::{ids::ProviderKey, sync::SyncWindow, time::CalendarDate};
use engine_provider::{Account as _, Bridged, Collected, Coverage, Finished, ReadFailure};

use super::*;
use crate::{
    capability::Negotiated,
    mock::{MockStream, Recorded, script, written},
};

const QRESYNC: &[&str] = &["QRESYNC"];
/// A server that keeps mod-sequences and does not say what vanished, and one with neither: the
/// adapter reads both the same way, so their transcripts differ in nothing but this.
const WITHOUT: [&[&str]; 2] = [&["CONDSTORE"], &["IMAP4rev1"]];

fn account() -> AccountId {
    AccountId::try_from("acct-1").unwrap()
}

fn inbox() -> MailboxId {
    MailboxId::try_from("INBOX").unwrap()
}

/// `SELECT` (or `EXAMINE`) of a folder at `validity` that never lost a message, its next UID and
/// mod-sequence.
fn opened(tag: &str, validity: u32, uid_next: u32, modseq: u64) -> String {
    opened_holding(uid_next - 1, tag, validity, uid_next, modseq)
}

/// [`opened`], of a folder that holds `exists` messages.
fn opened_holding(exists: u32, tag: &str, validity: u32, uid_next: u32, modseq: u64) -> String {
    format!(
        "* {exists} EXISTS\r\n* OK [UIDVALIDITY {validity}] v\r\n* OK [UIDNEXT {uid_next}] n\r\n\
         * OK [HIGHESTMODSEQ {modseq}] m\r\n{tag} OK [READ-WRITE] done\r\n"
    )
}

fn whole(uid: u32) -> String {
    format!(
        "* {uid} FETCH (UID {uid} FLAGS () INTERNALDATE \"18-Mar-2026 10:00:00 +0000\" \
         RFC822.SIZE 10 ENVELOPE (NIL \"s{uid}\" NIL NIL NIL NIL NIL NIL NIL \"<m{uid}@h>\") \
         BODY[HEADER.FIELDS (REFERENCES CONTENT-TYPE CONTENT-DISPOSITION)] \"\")\r\n"
    )
}

fn messages(tag: &str, uids: &[u32]) -> String {
    let lines: String = uids.iter().map(|&uid| whole(uid)).collect();
    done(tag, &lines)
}

fn done(tag: &str, lines: &str) -> String {
    let mut out = lines.to_owned();
    write!(out, "{tag} OK done\r\n").unwrap();
    out
}

/// A provider over one session that answers `replies` and is then cut off.
async fn provider(
    capabilities: &[&str],
    replies: &[String],
) -> (ImapProvider<MockStream>, Recorded) {
    let mut server = vec!["* OK ready\r\n"];
    server.extend(replies.iter().map(String::as_str));
    let (stream, recorded) = MockStream::recounting(script(&server));
    let mut conn = Connection::open(stream).await.unwrap();
    let capabilities: Vec<String> = capabilities.iter().map(|&c| c.to_owned()).collect();
    conn.negotiated = Negotiated::from_capabilities(&capabilities);
    if capabilities.iter().any(|atom| atom == "QRESYNC") {
        conn.force_enabled("QRESYNC");
    }
    (ImapProvider::with_connection(conn, inbox()), recorded)
}

fn checkpoint(state: &str) -> Checkpoint {
    let scope = SyncScope::ImapMailbox {
        account: account(),
        mailbox: inbox(),
    };
    Checkpoint::new(FeedScope::new(scope, RAW_STATE_FEED), SyncState::new(state))
}

/// Two messages a group, so a folder of four is read in two parts.
const TUNING: FeedTuning = FeedTuning {
    fetch_batch: 2,
    chunk_size: 0,
};

/// Every item of a pass over `feed`, and its failure if it had one.
async fn items(
    feed: &dyn MailFeed,
    from: Option<&Checkpoint>,
    window: SyncWindow,
) -> (Vec<FeedItem>, Option<PassFailure>) {
    let scope = feed.scopes().remove(0);
    let mut pass = feed.pass(&scope, from, MailboxWindows::new(window), TUNING);
    let mut items = Vec::new();
    loop {
        match pass.next().await {
            Ok(FeedItem::End(outcome)) => {
                items.push(FeedItem::End(outcome));
                return (items, None);
            }
            Ok(item) => items.push(item),
            Err(failure) => return (items, Some(failure)),
        }
    }
}

/// The end of one pass from `from`.
async fn end(
    capabilities: &[&str],
    from: Option<&str>,
    replies: &[String],
) -> Result<PassOutcome, PassFailure> {
    end_within(SyncWindow::full(), capabilities, from, replies).await
}

async fn end_within(
    window: SyncWindow,
    capabilities: &[&str],
    from: Option<&str>,
    replies: &[String],
) -> Result<PassOutcome, PassFailure> {
    let (provider, _) = provider(capabilities, replies).await;
    let from = from.map(checkpoint);
    let feed = provider.folder_feed(&account());
    let (mut items, failure) = items(&feed, from.as_ref(), window).await;
    match (items.pop(), failure) {
        (Some(FeedItem::End(outcome)), None) => Ok(outcome),
        (_, Some(failure)) => Err(failure),
        (last, None) => panic!("no end after {last:?}"),
    }
}

/// One pass read by a host that decides from it.
async fn collected(
    capabilities: &[&str],
    from: Option<&str>,
    replies: &[String],
) -> Result<Collected, Box<ReadFailure>> {
    let (provider, _) = provider(capabilities, replies).await;
    let from = from.map(checkpoint);
    let feed = provider.folder_feed(&account());
    let scope = feed.scope();
    let window = MailboxWindows::new(SyncWindow::full());
    Collected::read(&feed, &scope, from.as_ref(), window, TUNING).await
}

fn finished(collected: Result<Collected, Box<ReadFailure>>) -> Finished {
    match collected {
        Ok(Collected::Finished(finished)) => finished,
        other => panic!("not finished: {other:?}"),
    }
}

fn complete(to: &str, fell_back: bool) -> PassOutcome {
    PassOutcome::Complete {
        to: checkpoint(to),
        window: MailboxWindows::new(SyncWindow::full()),
        fell_back,
    }
}

fn exhausted(from: &str, to: &str) -> PassOutcome {
    PassOutcome::Exhausted {
        from: checkpoint(from),
        to: checkpoint(to),
    }
}

#[tokio::test]
async fn the_feed_of_a_bound_folder_offers_its_scope_alone_and_asks_nothing_to_say_so() {
    let (provider, recorded) = provider(QRESYNC, &[]).await;
    let feed = provider.folder_feed(&account());
    let scopes = feed.scopes();
    assert_eq!(scopes, [checkpoint("v1;n1").scope().clone()]);
    assert_eq!(feed.scope_for(&inbox()).as_ref(), Some(&scopes[0]));
    assert_eq!(
        feed.scope_for(&MailboxId::try_from("Archive").unwrap()),
        None
    );
    assert_eq!(feed.guarantee(), FeedGuarantee::EndsExplicitly);
    assert!(
        provider.mail_feed(&account()).is_none(),
        "a sync host reads this provider through `stream_email`"
    );

    // Another folder's scope, another feed's version, and a checkpoint of either.
    let elsewhere = FeedScope::new(
        SyncScope::ImapMailbox {
            account: account(),
            mailbox: MailboxId::try_from("Archive").unwrap(),
        },
        RAW_STATE_FEED,
    );
    let newer = FeedScope::new(scopes[0].scope().clone(), RAW_STATE_FEED + 1);
    let window = || MailboxWindows::new(SyncWindow::full());
    for foreign in [&elsewhere, &newer] {
        let from = Checkpoint::new(foreign.clone(), SyncState::new("v1000;n5;g2;r"));
        for (scope, from) in [(foreign, None), (&scopes[0], Some(&from))] {
            let refused = feed.pass(scope, from, window(), TUNING).next().await;
            assert!(matches!(refused, Err(PassFailure::InvalidCursor)));
        }
    }
    assert_eq!(written(&recorded), "", "refused before any I/O");
}

#[tokio::test]
async fn a_first_sync_of_two_parts_checkpoints_the_first_and_is_complete_after_the_second() {
    for capabilities in [QRESYNC, WITHOUT[0], WITHOUT[1]] {
        let (provider, recorded) = provider(
            capabilities,
            &[
                opened("a1", 1000, 5, 7),
                messages("a2", &[3, 4]),
                messages("a3", &[1, 2]),
                opened("a4", 1000, 5, 7),
            ],
        )
        .await;
        let feed = provider.folder_feed(&account());
        let (items, failure) = items(&feed, None, SyncWindow::full()).await;
        assert!(failure.is_none(), "{failure:?}");
        let [
            FeedItem::Changes(SyncKind::Delta, first),
            FeedItem::Checkpoint(between),
            FeedItem::Changes(SyncKind::Snapshot, last),
            FeedItem::End(outcome),
        ] = items.as_slice()
        else {
            panic!("{items:?}");
        };
        assert_eq!((first.changed.len(), last.changed.len()), (2, 2));
        assert_eq!(last.present.len(), 4);
        assert_eq!(between.state().as_str(), "v1000;n5;g2;m7;b3");
        assert_eq!(outcome, &complete("v1000;n5;g2;m7;r", false));
        assert!(
            written(&recorded).contains("a4 EXAMINE \"INBOX\"\r\n"),
            "{}",
            written(&recorded)
        );
    }
}

#[tokio::test]
async fn the_kind_of_session_decides_how_a_pass_from_a_reconciled_folder_ends() {
    const FROM: &str = "v1000;n5;g2;m7;r";
    let delta = [
        opened("a1", 1000, 5, 9),
        done("a2", "* VANISHED (EARLIER) 2\r\n"),
        opened("a3", 1000, 5, 9),
    ];
    let outcome = end(QRESYNC, Some(FROM), &delta).await.unwrap();
    assert_eq!(outcome, exhausted(FROM, "v1000;n5;g2;m9;r"));

    let flags = "* 1 FETCH (UID 1 FLAGS ())\r\n* 2 FETCH (UID 3 FLAGS (\\Seen))\r\n";
    let reconcile = [
        opened_holding(2, "a1", 1000, 5, 9),
        done("a2", "* 1 FETCH (UID 1 FLAGS ())\r\n"),
        done("a3", flags),
        opened_holding(2, "a4", 1000, 5, 9),
    ];
    for capabilities in WITHOUT {
        let outcome = end(capabilities, Some(FROM), &reconcile).await.unwrap();
        assert_eq!(outcome, complete("v1000;n5;g2;m9;r", true));
    }

    // Yahoo: the mod-sequence moves on every change, so one that did not ends the delta.
    let unchanged = [opened("a1", 1000, 5, 7), opened("a2", 1000, 5, 7)];
    let outcome = end(&["XYMHIGHESTMODSEQ"], Some(FROM), &unchanged).await;
    assert_eq!(outcome.unwrap(), exhausted(FROM, FROM));
}

#[tokio::test]
async fn a_session_that_gained_qresync_reads_an_older_cursors_folder_whole_once() {
    let snapshot = [
        opened("a1", 1000, 3, 7),
        messages("a2", &[1, 2]),
        opened("a3", 1000, 3, 7),
    ];
    let outcome = end(QRESYNC, Some("v1000;n3;g2;r"), &snapshot).await;
    assert_eq!(outcome.unwrap(), complete("v1000;n3;g2;m7;r", true));
}

#[tokio::test]
async fn a_cursor_of_another_numbering_is_a_resync() {
    let snapshot = [
        opened("a1", 1001, 3, 7),
        messages("a2", &[1, 2]),
        opened("a3", 1001, 3, 7),
    ];
    // A reconciled cursor, and one of a backfill that had not finished.
    for from in ["v1000;n9;g2;m7;r", "v1000;n9;g2;m7;b4"] {
        for capabilities in [QRESYNC, WITHOUT[0], WITHOUT[1]] {
            let done = finished(collected(capabilities, Some(from), &snapshot).await);
            assert!(matches!(
                done.coverage(),
                Coverage::Everything {
                    fell_back: true,
                    ..
                }
            ));
            let present: Vec<&str> = done
                .changes()
                .present
                .iter()
                .map(ProviderKey::as_str)
                .collect();
            assert_eq!(present.len(), 2);
            assert!(present.iter().all(|key| key.starts_with("imap:v1001:")));
        }
    }
}

/// A window search the server cut at its limit is answered from each message's date, so the pass
/// is as complete as it says.
#[tokio::test]
async fn a_pass_under_a_message_limit_is_complete_over_all_of_the_window() {
    let dates = "* 1 FETCH (UID 1 INTERNALDATE \"18-Mar-2026 10:00:00 +0000\")\r\n\
                 * 2 FETCH (UID 2 INTERNALDATE \"18-Mar-2025 10:00:00 +0000\")\r\n";
    let (provider, recorded) = provider(
        &["MESSAGELIMIT=2"],
        &[
            opened("a1", 1000, 5, 7),
            done("a2", "* SEARCH 3 4\r\n"),
            done("a3", dates),
            done("a4", "* 3 FETCH (UID 3 INTERNALDATE \"18-Mar-2026 10:00:00 +0000\")\r\n* 4 FETCH (UID 4 INTERNALDATE \"18-Mar-2026 10:00:00 +0000\")\r\n"),
            messages("a5", &[3, 4]),
            messages("a6", &[1]),
            opened("a7", 1000, 5, 7),
        ],
    )
    .await;
    let feed = provider.folder_feed(&account());
    let floor = SyncWindow::since(CalendarDate::new(2026, 1, 1).unwrap());
    let (items, failure) = items(&feed, None, floor).await;
    assert!(failure.is_none(), "{failure:?}: {}", written(&recorded));
    let Some(FeedItem::End(PassOutcome::Complete { window, .. })) = items.last() else {
        panic!("{items:?}");
    };
    assert_eq!(window, &MailboxWindows::new(floor));
    let present: usize = items
        .iter()
        .map(|item| match item {
            FeedItem::Changes(_, changes) => changes.present.len(),
            _ => 0,
        })
        .sum();
    assert_eq!(present, 3, "the search alone named two");
}

/// The bridge reads the same stream, so every item before the end is the same: a host moves from
/// one to the other on the cursors it has.
#[tokio::test]
async fn the_items_before_the_end_are_those_the_bridge_reads() {
    let first = [
        opened("a1", 1000, 5, 7),
        messages("a2", &[3, 4]),
        messages("a3", &[1, 2]),
        opened("a4", 1000, 5, 7),
    ];
    let delta = [
        opened("a1", 1000, 6, 9),
        done(
            "a2",
            "* VANISHED (EARLIER) 2\r\n* 1 FETCH (UID 1 FLAGS (\\Seen))\r\n",
        ),
        messages("a3", &[5]),
        opened("a4", 1000, 6, 9),
    ];
    for (from, replies) in [(None, &first), (Some("v1000;n5;g2;m7;r"), &delta)] {
        let from = from.map(checkpoint);
        let (own, _) = provider(QRESYNC, replies).await;
        let feed = own.folder_feed(&account());
        let (mut own, failure) = items(&feed, from.as_ref(), SyncWindow::full()).await;
        assert!(failure.is_none(), "{failure:?}");
        let (bridged, _) = provider(QRESYNC, replies).await;
        let bridged = Bridged::new(bridged, account());
        let feed = bridged.mail_feed().unwrap();
        let (mut bridged, _) = items(feed, from.as_ref(), SyncWindow::full()).await;
        let ends = (own.pop().unwrap(), bridged.pop().unwrap());
        assert_eq!(own, bridged);
        if from.is_some() {
            assert!(
                matches!(
                    ends,
                    (
                        FeedItem::End(PassOutcome::Exhausted { .. }),
                        FeedItem::End(PassOutcome::Progress { .. })
                    )
                ),
                "{ends:?}"
            );
        }
    }
}

/// The depth a provider is built with is `stream_email`'s default, not the feed's: asked for
/// everything, the feed reads everything, so mail from before that depth is not missing.
#[tokio::test]
async fn a_provider_built_with_a_depth_reads_the_window_its_feed_is_asked_for() {
    let (mut provider, recorded) = provider(
        QRESYNC,
        &[
            opened("a1", 1000, 5, 7),
            messages("a2", &[3, 4]),
            messages("a3", &[1, 2]),
            opened("a4", 1000, 5, 7),
        ],
    )
    .await;
    provider.since = Some(time::Date::from_calendar_date(2026, time::Month::July, 1).unwrap());
    let feed = provider.folder_feed(&account());
    let scope = feed.scope();
    let asked = MailboxWindows::new(SyncWindow::full());
    let read = Collected::read(&feed, &scope, None, asked.clone(), TUNING).await;
    let done = finished(read);
    let Coverage::Everything { window, .. } = done.coverage() else {
        panic!("{:?}", done.coverage());
    };
    assert_eq!(window, &asked);
    // Mail of March, before the provider's own depth.
    assert_eq!(done.changes().changed.len(), 4);
    let sent = written(&recorded);
    assert!(!sent.contains("SEARCH"), "{sent}");
}

#[path = "feed_held_tests.rs"]
mod held;

#[path = "feed_interrupted_tests.rs"]
mod interrupted;

#[path = "feed_short_answer_tests.rs"]
mod short_answers;
