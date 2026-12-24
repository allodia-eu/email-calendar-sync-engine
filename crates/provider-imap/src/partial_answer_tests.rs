//! Answers that do not cover what was asked, or not of the mailbox that was opened: none of them
//! may read as the whole, since what a whole answer leaves out is removed from the store.

use core::fmt::Write as _;

use engine_core::{
    error::FailureClass,
    ids::{MailboxId, ProviderKey},
    sync::{SyncState, SyncWindow},
};
use engine_provider::{EmailChunk, MessageDetail, ProviderError, SyncKind};
use futures_util::StreamExt;

use crate::{
    capability::Negotiated,
    mock::{MockStream, Recorded, script, written},
    stream::stream_email,
    sync::test_support::{Pass, sync_page},
    transport::Connection,
};

fn inbox() -> MailboxId {
    MailboxId::try_from("INBOX").unwrap()
}

/// A `SELECT` answer over UIDs below `uid_next`, `modseq` being its response code.
fn select(uid_next: u32, modseq: &str) -> String {
    format!(
        "* 4 EXISTS\r\n* OK [UIDVALIDITY 1000] v\r\n* OK [UIDNEXT {uid_next}] n\r\n\
         * OK [{modseq}] m\r\na1 OK [READ-WRITE] done\r\n"
    )
}

fn whole(uid: u32) -> String {
    format!(
        "* {uid} FETCH (UID {uid} FLAGS () INTERNALDATE \"18-Mar-2026 10:00:00 +0000\" \
         RFC822.SIZE 10 ENVELOPE (NIL \"s{uid}\" NIL NIL NIL NIL NIL NIL NIL \"<m{uid}@h>\") \
         BODY[HEADER.FIELDS (REFERENCES CONTENT-TYPE CONTENT-DISPOSITION)] \"\")\r\n"
    )
}

fn answer(tag: &str, lines: &[&str]) -> String {
    let mut out = lines.concat();
    write!(out, "{tag} OK done\r\n").unwrap();
    out
}

async fn session(capabilities: &[&str], replies: &[&str]) -> (Connection<MockStream>, Recorded) {
    let mut server = vec!["* OK ready\r\n"];
    server.extend_from_slice(replies);
    let (stream, recorded) = MockStream::new(script(&server));
    let mut conn = Connection::open(stream).await.unwrap();
    let capabilities: Vec<String> = capabilities.iter().map(|&c| c.to_owned()).collect();
    conn.negotiated = Negotiated::from_capabilities(&capabilities);
    if capabilities.iter().any(|atom| atom == "QRESYNC") {
        conn.force_enabled("QRESYNC");
    }
    (conn, recorded)
}

async fn delta(capabilities: &[&str], cursor: &str, replies: &[&str]) -> (Pass, String) {
    let (mut conn, recorded) = session(capabilities, replies).await;
    let cursor = SyncState::new(cursor);
    let page = sync_page(&mut conn, &inbox(), Some(&cursor), 0, SyncWindow::full())
        .await
        .unwrap();
    (page, written(&recorded))
}

/// Every chunk of a pass, and the failure that ended it, if one did.
async fn streamed(
    capabilities: &[&str],
    cursor: Option<&str>,
    replies: &[&str],
) -> (Vec<EmailChunk>, Option<ProviderError>) {
    let (mut conn, _) = session(capabilities, replies).await;
    let cursor = cursor.map(SyncState::new);
    let mailbox = inbox();
    let mut pass = Box::pin(stream_email(
        &mut conn,
        None,
        &mailbox,
        cursor.as_ref(),
        SyncWindow::full(),
        2,
        0,
        MessageDetail::Full,
        crate::unanswered::Unread::PassedOver,
    ));
    let mut chunks = Vec::new();
    while let Some(item) = pass.next().await {
        match item {
            Ok(chunk) => chunks.push(chunk),
            Err(err) => return (chunks, Some(err)),
        }
    }
    (chunks, None)
}

fn present(page: &Pass) -> Vec<&str> {
    page.present.iter().map(ProviderKey::as_str).collect()
}

const QRESYNC: &[&str] = &["QRESYNC"];

#[tokio::test]
async fn a_vanished_set_that_cannot_be_read_whole_is_replaced_by_a_listing() {
    for vanished in ["2,x:9", ""] {
        let state = answer("a2", &[&format!("* VANISHED (EARLIER) {vanished}\r\n")]);
        let listing = answer("a3", &["* SEARCH 1 4\r\n"]);
        let (page, sent) = delta(
            QRESYNC,
            "v1000;n5;g1;m7;r",
            &[&select(5, "HIGHESTMODSEQ 9"), &state, &listing],
        )
        .await;
        assert_eq!(page.kind, SyncKind::Snapshot);
        assert_eq!(
            present(&page),
            ["imap:v1000:u1@INBOX", "imap:v1000:u4@INBOX"]
        );
        assert!(sent.contains("a3 UID SEARCH ALL\r\n"), "{sent}");
    }
}

#[tokio::test]
async fn a_delta_under_a_message_limit_is_asked_in_parts_only_when_it_was_cut() {
    let flags = |uids: &[u32]| {
        uids.iter().fold(String::new(), |mut rows, uid| {
            write!(rows, "* {uid} FETCH (UID {uid} FLAGS (\\Seen))\r\n").unwrap();
            rows
        })
    };
    let arrivals = |first: u32| {
        [
            answer(&format!("a{first}"), &[&whole(5), &whole(6), &whole(7)]),
            answer(&format!("a{}", first + 1), &[&whole(8)]),
        ]
    };
    let limited = &["QRESYNC", "MESSAGELIMIT=3"];
    let all = "a2 UID FETCH 1:4 (UID FLAGS) (CHANGEDSINCE 7 VANISHED)\r\n";

    let [first, second] = arrivals(3);
    let small = answer("a2", &[&flags(&[1]), "* VANISHED (EARLIER) 2,4\r\n"]);
    let select = select(9, "HIGHESTMODSEQ 9");
    let replies = [select.as_str(), &small, &first, &second];
    let (page, sent) = delta(limited, "v1000;n5;g1;m7;r", &replies).await;
    assert_eq!(page.kind, SyncKind::Delta);
    assert_eq!((page.patched.len(), page.removed.len()), (1, 2));
    assert_eq!(page.changed.len(), 4);
    assert!(sent.contains(all), "{sent}");
    assert_eq!(sent.matches("CHANGEDSINCE").count(), 1, "{sent}");
    for arriving in ["a3 UID FETCH 5:7 (", "a4 UID FETCH 8:8 ("] {
        assert!(sent.contains(arriving), "{arriving} in {sent}");
    }

    // Cut by its own word, by its size, and refused for it.
    let [first, second] = arrivals(5);
    for cut in [
        "* VANISHED (EARLIER) 4\r\na2 OK [MESSAGELIMIT 3 2] partial\r\n",
        &answer("a2", &[&flags(&[1, 2, 3])]),
        "a2 NO [MESSAGELIMIT 3] too many\r\n",
        "a2 NO [LIMIT] too many\r\n",
    ] {
        let below = answer("a3", &[&flags(&[1, 3]), "* VANISHED (EARLIER) 2\r\n"]);
        let above = answer("a4", &["* VANISHED (EARLIER) 4\r\n"]);
        let replies = [select.as_str(), cut, &below, &above, &first, &second];
        let (page, sent) = delta(limited, "v1000;n5;g1;m7;r", &replies).await;
        assert_eq!(page.kind, SyncKind::Delta, "{cut}");
        assert_eq!((page.patched.len(), page.removed.len()), (2, 2), "{cut}");
        for expected in [
            all,
            "a3 UID FETCH 1:3 (UID FLAGS) (CHANGEDSINCE 7 VANISHED)\r\n",
            "a4 UID FETCH 4:4 (UID FLAGS) (CHANGEDSINCE 7 VANISHED)\r\n",
        ] {
            assert!(sent.contains(expected), "{expected} in {sent}");
        }
    }
}

/// `CHANGEDSINCE` from a value the mailbox is no longer at, or has none of, answers nothing, and
/// that would read as nothing having changed.
#[tokio::test]
async fn a_mailbox_below_the_baseline_or_without_one_is_read_for_its_flags_and_keys() {
    for code in ["HIGHESTMODSEQ 5", "NOMODSEQ"] {
        let flags = answer(
            "a2",
            &["* 1 FETCH (UID 1 FLAGS (\\Seen))\r\n* 2 FETCH (UID 4 FLAGS ())\r\n"],
        );
        let select = select(5, code).replace("4 EXISTS", "2 EXISTS");
        let (page, sent) = delta(QRESYNC, "v1000;n5;g1;m7;r", &[&select, &flags]).await;
        assert_eq!(page.kind, SyncKind::Snapshot, "{code}");
        assert_eq!(page.patched.len(), 2, "{code}");
        assert_eq!(page.changed, [], "{code}");
        assert_eq!(present(&page).len(), 2, "{code}");
        assert!(!sent.contains("CHANGEDSINCE"), "{code}: {sent}");
    }
}

#[tokio::test]
async fn a_mailbox_that_never_states_a_modseq_is_not_fetched_again_on_every_pass() {
    let flags = answer("a2", &["* 1 FETCH (UID 1 FLAGS ())\r\n"]);
    let select = select(5, "NOMODSEQ").replace("4 EXISTS", "1 EXISTS");
    let (page, _) = delta(QRESYNC, "v1000;n5;g1;r", &[&select, &flags]).await;
    assert_eq!(page.changed, []);
    assert_eq!(page.next_cursor.as_str(), "v1000;n5;g1;r");
}

/// Another client flags a message while its group is on its way.
#[tokio::test]
async fn a_flag_change_during_a_backfill_is_no_message() {
    let interleaved = "* 1 FETCH (UID 1 FLAGS (\\Flagged) MODSEQ (9))\r\n";
    let (chunks, failure) = streamed(
        QRESYNC,
        None,
        &[
            &select(5, "HIGHESTMODSEQ 7"),
            &answer("a2", &[&whole(3), interleaved, &whole(4)]),
            &answer("a3", &[&whole(1), &whole(2)]),
        ],
    )
    .await;
    assert!(failure.is_none(), "{failure:?}");
    let subjects: Vec<_> = chunks
        .iter()
        .flat_map(|chunk| &chunk.changed)
        .map(|message| message.envelope.subject.clone().unwrap_or_default())
        .collect();
    assert_eq!(subjects, ["s3", "s4", "s1", "s2"]);
    // The change is after the mod-sequence the backfill ends on, so the delta after it reports it.
    let last = chunks.last().unwrap();
    assert!(last.is_reconcile_final());
    assert_eq!(
        last.advance_to.as_ref().unwrap().as_str(),
        "v1000;n5;g1;m7;r"
    );

    // The same in a folder that was renumbered.
    let (page, _) = delta(
        QRESYNC,
        "v999;n5;g1;m7;r",
        &[
            &select(3, "HIGHESTMODSEQ 7").replace("4 EXISTS", "2 EXISTS"),
            &answer("a2", &[&whole(1), interleaved, &whole(2)]),
        ],
    )
    .await;
    assert_eq!(page.changed.len(), 2);
}

/// The server renumbers the folder between two groups, or within a delta. Nothing is concluded
/// from what was read across it, and the next pass is a resync, so the failure is no lasting one.
#[tokio::test]
async fn a_folder_renumbered_while_it_is_read_fails_the_pass_for_now() {
    let moved = "* OK [UIDVALIDITY 1001] renumbered\r\n";
    let backfill = [
        select(5, "HIGHESTMODSEQ 7"),
        answer("a2", &[&whole(3), &whole(4)]),
        answer("a3", &[moved, &whole(1)]),
    ];
    let qresync = [select(5, "HIGHESTMODSEQ 9"), answer("a2", &[moved])];
    let listing = [
        select(5, "HIGHESTMODSEQ 7"),
        answer("a2", &[]),
        answer("a3", &[moved, "* SEARCH 1\r\n"]),
    ];
    let flags = [select(5, "HIGHESTMODSEQ 9"), answer("a2", &[moved])];
    let cases = [
        (QRESYNC, None, &backfill[..], 1),
        (QRESYNC, Some("v1000;n5;g1;m7;r"), &qresync[..], 0),
        (QRESYNC, Some("v1000;n5;g1;m7"), &listing[..], 0),
        (&["IMAP4rev1"][..], Some("v1000;n5;g1;r"), &flags[..], 0),
    ];
    for (capabilities, cursor, replies, before) in cases {
        let replies: Vec<&str> = replies.iter().map(String::as_str).collect();
        let (chunks, failure) = streamed(capabilities, cursor, &replies).await;
        let failure = failure.unwrap_or_else(|| panic!("{cursor:?} ended"));
        assert_eq!(failure.class(), FailureClass::Retryable, "{cursor:?}");
        assert_eq!(chunks.len(), before, "{cursor:?}");
        assert!(chunks.iter().all(|chunk| !chunk.is_reconcile_final()));
    }

    // The same value repeated is no change.
    let same = answer("a2", &["* OK [UIDVALIDITY 1000] still\r\n"]);
    let (_, failure) = streamed(
        QRESYNC,
        Some("v1000;n5;g1;m7;r"),
        &[&select(5, "HIGHESTMODSEQ 9"), &same],
    )
    .await;
    assert!(failure.is_none(), "{failure:?}");
}
