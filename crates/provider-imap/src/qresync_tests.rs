//! Offline tests for the QRESYNC incremental delta, replaying the **exact** bytes
//! captured from a live Stalwart session (an observed provider transcript, per
//! `providers.md`).

use engine_core::mail::{Keyword, SystemKeyword};

use super::*;
use crate::mock::{MockStream, script, written};

/// Opens a connection over `server` and logs in (consuming the greeting + `a1`).
async fn logged_in(server: Vec<u8>) -> Connection<MockStream> {
    let (stream, _) = MockStream::recounting(server);
    let mut conn = Connection::open(stream).await.unwrap();
    conn.login("alice", "pw").await.unwrap();
    conn
}

/// A connection with a folder of `exists` messages open, and what was written to it.
async fn opened(
    exists: u32,
    uid_next: u32,
    replies: &[&str],
) -> (Connection<MockStream>, crate::mock::Recorded) {
    let select = format!(
        "* {exists} EXISTS\r\n* OK [UIDVALIDITY 1000] v\r\n* OK [UIDNEXT {uid_next}] n\r\n\
         a2 OK done\r\n"
    );
    let mut server = vec![GREETING, LOGIN_OK, select.as_str()];
    server.extend_from_slice(replies);
    let (stream, recorded) = MockStream::recounting(script(&server));
    let mut conn = Connection::open(stream).await.unwrap();
    conn.login("alice", "pw").await.unwrap();
    conn.select("INBOX").await.unwrap();
    (conn, recorded)
}

fn inbox() -> MailboxId {
    MailboxId::try_from("INBOX").unwrap()
}

fn system(keyword: SystemKeyword) -> Keyword {
    Keyword::system(keyword)
}

/// The baseline of a folder the prior pass left reconciled.
fn since(modseq: u64, synced_below: u32) -> Baseline {
    Baseline {
        modseq,
        synced_below,
        reconciled: true,
    }
}

const GREETING: &str = "* OK ready\r\n";
const LOGIN_OK: &str = "a1 OK LOGIN ok\r\n";

/// Stalwart's real answer to the state half — `UID FETCH 1:68 (UID FLAGS)
/// (CHANGEDSINCE 225 VANISHED)` after UID 56 was flagged and UID 68 expunged.
///
/// The `MODSEQ (227)` is the server's, not ours: with CONDSTORE enabled it must attach
/// one to every `FETCH` a `CHANGEDSINCE` caused (RFC 7162 §3.1.4.1). The parser ignores
/// it. Note the absent `ENVELOPE` — that is the point of this half, and what routes the
/// row to `patched`.
const STATE_HALF: &str = "* VANISHED (EARLIER) 68\r\n\
     * 2 FETCH (UID 56 FLAGS (\\Flagged \\Seen) MODSEQ (227))\r\n\
     a2 OK UID FETCH completed\r\n";

#[tokio::test]
async fn a_flag_change_to_synced_mail_costs_flags_alone() {
    let server = script(&[GREETING, LOGIN_OK, STATE_HALF]);
    let (stream, recorded) = MockStream::recounting(server);
    let mut conn = Connection::open(stream).await.unwrap();
    conn.login("alice", "pw").await.unwrap();

    // Prior UIDNEXT 69 == this SELECT's, so nothing arrived: the state half is the
    // whole pass.
    let page = delta_page(
        &mut conn,
        &inbox(),
        2_021_165_119,
        since(225, 69),
        69,
        None,
        DatedSearch::default(),
        engine_provider::MessageDetail::Full,
    )
    .await
    .unwrap();

    assert!(matches!(page.end, End::Changes(_)), "{:?}", page.end);

    // The flag change is a state change, not a message — nothing here can rewrite the
    // stored subject, sender or preview.
    assert!(
        page.changed.is_empty(),
        "a flag change is not a whole object"
    );
    assert_eq!(page.patched.len(), 1);
    let change = &page.patched[0];
    assert_eq!(change.key.as_str(), "imap:v2021165119:u56@INBOX");
    assert!(change.state.keywords.contains(&system(SystemKeyword::Seen)));
    assert!(
        change
            .state
            .keywords
            .contains(&system(SystemKeyword::Flagged))
    );

    // The expunged UID is a removal — the store tombstones it inline (no snapshot).
    assert_eq!(page.removed.len(), 1);
    assert_eq!(page.removed[0].as_str(), "imap:v2021165119:u68@INBOX");

    // One command, and it asked for flags — not the envelope/bodystructure the old
    // shape pulled for every changed message.
    let sent = written(&recorded);
    assert!(
        sent.contains("UID FETCH 1:68 (UID FLAGS) (CHANGEDSINCE 225 VANISHED)"),
        "{sent}"
    );
    assert!(
        !sent.contains("ENVELOPE"),
        "a flag-only delta must not fetch metadata: {sent}"
    );
}

#[tokio::test]
async fn an_arrival_still_comes_back_whole() {
    // Prior UIDNEXT 10, current 12: UIDs below 10 are the state half (empty here), and
    // 10 upward are new — those need the metadata a first sync stores.
    let state = "a2 OK UID FETCH completed\r\n";
    let listed = "* SEARCH 11\r\na4 OK UID SEARCH completed\r\n";
    let arrivals = "* 5 FETCH (UID 11 FLAGS (\\Seen) \
         INTERNALDATE \"18-Mar-2026 10:00:00 +0000\" RFC822.SIZE 20 \
         ENVELOPE (NIL \"real subject\" ((\"A\" NIL \"a\" \"h\")) NIL NIL NIL NIL NIL NIL \"<m11@h>\") BODY[HEADER.FIELDS (REFERENCES CONTENT-TYPE CONTENT-DISPOSITION)] \"\")\r\n\
         a3 OK UID FETCH completed\r\n";
    let (mut conn, recorded) = opened(1, 12, &[state, arrivals, listed]).await;

    let page = delta_page(
        &mut conn,
        &inbox(),
        1000,
        since(9, 10),
        12,
        None,
        DatedSearch::default(),
        engine_provider::MessageDetail::Full,
    )
    .await
    .unwrap();

    assert_eq!(page.patched, []);
    assert_eq!(page.changed.len(), 1);
    assert_eq!(page.changed[0].id.as_str(), "imap:v1000:u11@INBOX");
    assert_eq!(
        page.changed[0].envelope.subject.as_deref(),
        Some("real subject")
    );

    let sent = written(&recorded);
    assert!(
        sent.contains("UID FETCH 1:9 (UID FLAGS) (CHANGEDSINCE 9 VANISHED)"),
        "{sent}"
    );
    // The arrivals half asks from the prior UIDNEXT up, with the full item list, and
    // needs no CHANGEDSINCE — a UID that high was assigned after the baseline.
    assert!(
        sent.contains("UID FETCH 10:11 (UID FLAGS INTERNALDATE"),
        "{sent}"
    );
}

#[tokio::test]
async fn an_idle_mailbox_does_not_refetch_its_newest_message() {
    // Nothing was assigned since the last sync, and a range from there up would run backwards or
    // name the newest message again (RFC 9051 §6.4.8).
    let state = "a2 OK UID FETCH completed\r\n";
    let (stream, recorded) = MockStream::recounting(script(&[GREETING, LOGIN_OK, state]));
    let mut conn = Connection::open(stream).await.unwrap();
    conn.login("alice", "pw").await.unwrap();

    let page = delta_page(
        &mut conn,
        &inbox(),
        1000,
        since(9, 10),
        10,
        None,
        DatedSearch::default(),
        engine_provider::MessageDetail::Full,
    )
    .await
    .unwrap();

    assert_eq!(page.changed, []);
    let sent = written(&recorded);
    assert!(
        !sent.contains("UID FETCH 10"),
        "no arrivals fetch when UIDNEXT has not moved: {sent}"
    );
}

#[tokio::test]
async fn a_mailbox_with_nothing_synced_yet_asks_only_for_arrivals() {
    // A prior UIDNEXT of 1 means the mailbox was empty at the last sync: there is no
    // already-synced half to reconcile and nothing an expunge could remove from us, so
    // the state command (and its `1:0` range) is never issued.
    let arrivals = "* 1 FETCH (UID 1 FLAGS () \
         INTERNALDATE \"18-Mar-2026 10:00:00 +0000\" RFC822.SIZE 20 \
         ENVELOPE (NIL \"first\" ((\"A\" NIL \"a\" \"h\")) NIL NIL NIL NIL NIL NIL \"<m1@h>\") BODY[HEADER.FIELDS (REFERENCES CONTENT-TYPE CONTENT-DISPOSITION)] \"\")\r\n\
         a2 OK UID FETCH completed\r\n";
    let (stream, recorded) = MockStream::recounting(script(&[GREETING, LOGIN_OK, arrivals]));
    let mut conn = Connection::open(stream).await.unwrap();
    conn.login("alice", "pw").await.unwrap();

    let page = delta_page(
        &mut conn,
        &inbox(),
        1000,
        since(1, 1),
        2,
        None,
        DatedSearch::default(),
        engine_provider::MessageDetail::Full,
    )
    .await
    .unwrap();

    assert_eq!(page.changed.len(), 1);
    assert_eq!(page.patched, []);
    let sent = written(&recorded);
    assert!(!sent.contains("1:0"), "no empty state range: {sent}");
    assert!(!sent.contains("CHANGEDSINCE"), "{sent}");
}

#[tokio::test]
async fn an_unsolicited_flag_row_becomes_a_state_change() {
    // Once CONDSTORE is on the server may interleave an *unsolicited* flag-only
    // `* n FETCH (UID x FLAGS (..) MODSEQ (..))` — no ENVELOPE — for a message another
    // client changed mid-fetch (RFC 7162 §3.2). Mapping it as a message would upsert an
    // empty envelope over UID 9's good metadata; it is a state change, and now says so.
    let state = "a2 OK UID FETCH completed\r\n";
    let listed = "* SEARCH 9 11\r\na4 OK UID SEARCH completed\r\n";
    let arrivals = "* 2 FETCH (UID 11 FLAGS (\\Flagged \\Seen) \
         INTERNALDATE \"18-Mar-2026 10:00:00 +0000\" RFC822.SIZE 20 \
         ENVELOPE (NIL \"real subject\" ((\"A\" NIL \"a\" \"h\")) NIL NIL NIL NIL NIL NIL \"<m2@h>\") BODY[HEADER.FIELDS (REFERENCES CONTENT-TYPE CONTENT-DISPOSITION)] \"\")\r\n\
         * 9 FETCH (UID 9 FLAGS (\\Seen) MODSEQ (40))\r\n\
         a3 OK UID FETCH completed\r\n";
    let (mut conn, _) = opened(2, 12, &[state, arrivals, listed]).await;

    let page = delta_page(
        &mut conn,
        &inbox(),
        1000,
        since(9, 10),
        12,
        None,
        DatedSearch::default(),
        engine_provider::MessageDetail::Full,
    )
    .await
    .unwrap();

    assert_eq!(page.changed.len(), 1, "only the solicited row is a message");
    assert_eq!(page.changed[0].id.as_str(), "imap:v1000:u11@INBOX");
    assert_eq!(
        page.changed[0].envelope.subject.as_deref(),
        Some("real subject"),
        "the solicited row keeps its real metadata"
    );
    assert_eq!(page.patched.len(), 1, "the notification is not discarded");
    assert_eq!(page.patched[0].key.as_str(), "imap:v1000:u9@INBOX");
    assert!(
        page.patched[0]
            .state
            .keywords
            .contains(&system(SystemKeyword::Seen))
    );
}

#[tokio::test]
async fn an_arrival_that_was_also_expunged_does_not_re_upsert_the_newest_stored_message() {
    // Mail arrived at UIDs 10 and 11 and was expunged again before this sync, so UIDNEXT moved to
    // 12 while nothing at or above 10 survives, and the answer to the arrivals holds a whole row
    // for UID 9, stored already. Taking that as an arrival would rewrite a good payload on a pass
    // whose whole point is that state moves without one.
    let state = "a2 OK UID FETCH completed\r\n";
    let listed = "* SEARCH 9\r\na4 OK UID SEARCH completed\r\n";
    let arrivals = "* 9 FETCH (UID 9 FLAGS (\\Seen) \
         INTERNALDATE \"18-Mar-2026 10:00:00 +0000\" RFC822.SIZE 20 \
         ENVELOPE (NIL \"already stored\" ((\"A\" NIL \"a\" \"h\")) NIL NIL NIL NIL NIL NIL \"<m9@h>\") BODY[HEADER.FIELDS (REFERENCES CONTENT-TYPE CONTENT-DISPOSITION)] \"\")\r\n\
         a3 OK UID FETCH completed\r\n";
    let (mut conn, _) = opened(1, 12, &[state, arrivals, listed]).await;

    let page = delta_page(
        &mut conn,
        &inbox(),
        1000,
        since(9, 10),
        12,
        None,
        DatedSearch::default(),
        engine_provider::MessageDetail::Full,
    )
    .await
    .unwrap();

    assert!(
        page.changed.is_empty(),
        "a UID below the prior UIDNEXT is not an arrival, whatever the range returned"
    );
    // Its flags are still the freshest word on it, so the row is kept as the state it is.
    assert_eq!(page.patched.len(), 1);
    assert_eq!(page.patched[0].key.as_str(), "imap:v1000:u9@INBOX");
}

#[tokio::test]
async fn a_qresync_delta_with_no_changes_is_empty() {
    // A `CHANGEDSINCE` that matched nothing: no FETCH rows, no VANISHED — a clean,
    // empty delta that still advances the cursor.
    let resp = "a2 OK UID FETCH completed\r\n";
    let mut conn = logged_in(script(&[GREETING, LOGIN_OK, resp])).await;

    let page = delta_page(
        &mut conn,
        &inbox(),
        1000,
        since(9, 5),
        5,
        None,
        DatedSearch::default(),
        engine_provider::MessageDetail::Full,
    )
    .await
    .unwrap();
    assert!(matches!(page.end, End::Changes(_)), "{:?}", page.end);
    assert_eq!(page.changed, []);
    assert_eq!(page.patched, []);
    assert_eq!(page.removed, []);
}

#[tokio::test]
async fn a_qresync_delta_surfaces_a_fetch_error() {
    // A tagged NO on the CHANGEDSINCE fetch propagates as a classified error (not a
    // silent empty delta), so the orchestrator can reclassify/retry.
    let resp = "a2 NO fetch failed\r\n";
    let mut conn = logged_in(script(&[GREETING, LOGIN_OK, resp])).await;
    let err = delta_page(
        &mut conn,
        &inbox(),
        1000,
        since(9, 5),
        5,
        None,
        DatedSearch::default(),
        engine_provider::MessageDetail::Full,
    )
    .await
    .unwrap_err();
    assert_eq!(
        err.failure_class(),
        engine_core::error::FailureClass::InvalidState
    );
}

#[tokio::test]
async fn a_vanished_range_expands_to_every_removed_key() {
    // QRESYNC may collapse a run of expunges into a `(EARLIER) 3:5,9` set; each UID
    // must become its own removal key.
    let resp = "* VANISHED (EARLIER) 3:5,9\r\na2 OK UID FETCH completed\r\n";
    let mut conn = logged_in(script(&[GREETING, LOGIN_OK, resp])).await;

    let page = delta_page(
        &mut conn,
        &inbox(),
        1000,
        since(7, 10),
        10,
        None,
        DatedSearch::default(),
        engine_provider::MessageDetail::Full,
    )
    .await
    .unwrap();
    let removed: Vec<&str> = page.removed.iter().map(ProviderKey::as_str).collect();
    assert_eq!(
        removed,
        [
            "imap:v1000:u3@INBOX",
            "imap:v1000:u4@INBOX",
            "imap:v1000:u5@INBOX",
            "imap:v1000:u9@INBOX",
        ]
    );
    assert_eq!(page.changed, []);
}

#[tokio::test]
async fn a_delta_over_a_folder_never_reconciled_lists_it_once_within_the_window() {
    // UID 2 went before the baseline, so no VANISHED names it; UID 3 since. The listing leaves
    // both out, and holds the arrival and the flagged message as well as the untouched one.
    let state = "* VANISHED (EARLIER) 3\r\n\
         * 1 FETCH (UID 1 FLAGS (\\Flagged) MODSEQ (12))\r\na2 OK done\r\n";
    let arrivals = "* 3 FETCH (UID 5 FLAGS () INTERNALDATE \"18-Mar-2026 10:00:00 +0000\" \
         RFC822.SIZE 20 ENVELOPE (NIL \"new\" NIL NIL NIL NIL NIL NIL NIL \"<m5@h>\") \
         BODY[HEADER.FIELDS (REFERENCES CONTENT-TYPE CONTENT-DISPOSITION)] \"\")\r\na3 OK done\r\n";
    let listing = "* SEARCH 1 4 5\r\na4 OK done\r\n";
    let (mut conn, recorded) = opened(3, 6, &[state, arrivals, listing]).await;

    let page = delta_page(
        &mut conn,
        &inbox(),
        1000,
        Baseline {
            reconciled: false,
            ..since(9, 5)
        },
        6,
        None,
        DatedSearch {
            since: Some("1-Jan-2026"),
            ..DatedSearch::default()
        },
        engine_provider::MessageDetail::Full,
    )
    .await
    .unwrap();

    let End::Listed(present, _) = page.end else {
        panic!("the pass reconciles: {:?}", page.end);
    };
    assert_eq!(present, [1, 4, 5].into());
    assert_eq!(page.changed.len(), 1);
    assert_eq!(page.patched.len(), 1);
    assert_eq!(page.removed.len(), 1);
    let sent = written(&recorded);
    assert!(sent.contains(" UID SEARCH SINCE 1-Jan-2026\r\n"), "{sent}");
}
