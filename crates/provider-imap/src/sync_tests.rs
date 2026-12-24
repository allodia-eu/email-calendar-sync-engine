//! Offline tests of whole passes over the bound mailbox, over a mock stream: a first sync, one that
//! replaces a cursor nothing can continue, and a QRESYNC delta.

use engine_core::{
    sync::{SyncState, SyncWindow},
    time::CalendarDate,
};
use engine_provider::SyncKind;

use super::{test_support::sync_page, *};
use crate::mock::{MockStream, script, written};

/// The window whose search names the first day of `month`: it asks from the day before its floor.
fn since(month: u8) -> SyncWindow {
    SyncWindow::since(CalendarDate::new(2026, month, 2).unwrap())
}

/// Opens a connection over `server` and logs in (consuming the greeting + `a1`).
async fn logged_in(server: Vec<u8>) -> Connection<MockStream> {
    let (stream, _) = MockStream::recounting(server);
    let mut conn = Connection::open(stream).await.unwrap();
    conn.login("alice", "pw").await.unwrap();
    conn
}

/// A `SELECT` response advertising a UID space and message count.
fn select_resp(tag: &str, validity: u32, uid_next: u32, exists: u32) -> String {
    format!(
        "* {exists} EXISTS\r\n* OK [UIDVALIDITY {validity}] v\r\n\
         * OK [UIDNEXT {uid_next}] n\r\n{tag} OK [READ-WRITE] done\r\n"
    )
}

/// A `FETCH` response with one row per UID (each seen, with a tiny envelope/bodystructure and
/// an empty echoed `References` header — what a server returns for the peek item).
fn fetch_resp(tag: &str, uids: &[u32]) -> String {
    use core::fmt::Write as _;
    let mut out = String::new();
    for (index, uid) in uids.iter().enumerate() {
        let seq = index + 1;
        write!(
            out,
            "* {seq} FETCH (UID {uid} FLAGS (\\Seen) \
             INTERNALDATE \"18-Mar-2026 10:00:00 +0000\" RFC822.SIZE 10 \
             ENVELOPE (NIL \"s{uid}\" NIL NIL NIL NIL NIL NIL NIL \"<m{uid}@h>\") \
             BODY[HEADER.FIELDS (REFERENCES CONTENT-TYPE CONTENT-DISPOSITION)] \"\")\r\n"
        )
        .unwrap();
    }
    write!(out, "{tag} OK FETCH done\r\n").unwrap();
    out
}

fn inbox() -> MailboxId {
    MailboxId::try_from("INBOX").unwrap()
}

const GREETING: &str = "* OK ready\r\n";
const LOGIN_OK: &str = "a1 OK LOGIN ok\r\n";

#[tokio::test]
async fn first_sync_snapshots_a_uid_window_newest_first() {
    // 8 messages, UIDNEXT 9 (UIDs 1..=8), in parts of 3: the newest three, 6:8, come first.
    let select = select_resp("a2", 1000, 9, 8);
    let parts = [
        fetch_resp("a3", &[6, 7, 8]),
        fetch_resp("a4", &[3, 4, 5]),
        fetch_resp("a5", &[1, 2]),
    ]
    .concat();
    let server = script(&[GREETING, LOGIN_OK, &select, &parts]);
    let (stream, recorded) = MockStream::recounting(server);
    let mut conn = Connection::open(stream).await.unwrap();
    conn.login("alice", "pw").await.unwrap();

    let page = sync_page(&mut conn, &inbox(), None, 3, SyncWindow::full())
        .await
        .unwrap();
    assert_eq!(page.kind, SyncKind::Snapshot);
    assert_eq!(page.total, Some(8));
    assert_eq!(page.changed.len(), 8);
    assert_eq!(page.present.len(), 8);
    assert_eq!(page.removed, []);
    assert_eq!(page.next_cursor.as_str(), "v1000;n9;g2;r");
    // The client fetched exactly the newest window, including the References and importance
    // headers.
    assert!(written(&recorded).contains(
        "UID FETCH 6:8 (UID FLAGS INTERNALDATE RFC822.SIZE ENVELOPE \
         BODY.PEEK[HEADER.FIELDS (REFERENCES IMPORTANCE X-MSMAIL-PRIORITY X-PRIORITY CONTENT-TYPE \
         CONTENT-DISPOSITION)])"
    ));
}

#[tokio::test]
async fn a_uidvalidity_reset_forces_a_snapshot() {
    // The cursor's validity (111) no longer matches the server's (222): the UID
    // space was renumbered, so the whole mailbox is rediscovered as a snapshot.
    let select = select_resp("a2", 222, 4, 3);
    let fetch = fetch_resp("a3", &[1, 2, 3]);
    let server = script(&[GREETING, LOGIN_OK, &select, &fetch]);
    let mut conn = logged_in(server).await;

    let stale = SyncState::new("v111;n9;g2");
    let page = sync_page(&mut conn, &inbox(), Some(&stale), 50, SyncWindow::full())
        .await
        .unwrap();
    assert_eq!(page.kind, SyncKind::Snapshot);
    assert_eq!(page.changed.len(), 3);
    // Keys embed the NEW validity, so every old-validity row tombstones.
    assert_eq!(page.changed[0].id.as_str(), "imap:v222:u1@INBOX");
    assert_eq!(page.present.len(), 3);
    assert_eq!(page.next_cursor.as_str(), "v222;n4;g2;r");
}

#[tokio::test]
async fn uid_next_is_derived_when_the_server_omits_it() {
    // SELECT advertises no UIDNEXT, so the client fetches the highest UID (`*`) to
    // derive the watermark before paging, and again when the folder is counted.
    let select = "* 3 EXISTS\r\n* OK [UIDVALIDITY 100] v\r\na2 OK [READ-WRITE] done\r\n";
    let derive = "* 3 FETCH (UID 3 RFC822.SIZE 10)\r\na3 OK FETCH done\r\n";
    let fetch = fetch_resp("a4", &[1, 2, 3]);
    let server = script(&[GREETING, LOGIN_OK, select, derive, &fetch, derive]);
    let (stream, recorded) = MockStream::recounting(server);
    let mut conn = Connection::open(stream).await.unwrap();
    conn.login("alice", "pw").await.unwrap();

    let page = sync_page(&mut conn, &inbox(), None, 50, SyncWindow::full())
        .await
        .unwrap();
    assert_eq!(page.kind, SyncKind::Snapshot);
    assert_eq!(page.changed.len(), 3);
    // Derived UIDNEXT = highest UID (3) + 1.
    assert_eq!(page.next_cursor.as_str(), "v100;n4;g2;r");
    assert!(written(&recorded).contains("UID FETCH * (UID RFC822.SIZE)"));
}

#[tokio::test]
async fn an_empty_mailbox_snapshots_to_nothing() {
    let select = select_resp("a2", 1000, 1, 0);
    let server = script(&[GREETING, LOGIN_OK, &select]);
    let mut conn = logged_in(server).await;

    let page = sync_page(&mut conn, &inbox(), None, 50, SyncWindow::full())
        .await
        .unwrap();
    assert_eq!(page.kind, SyncKind::Snapshot);
    assert_eq!(page.changed, []);
    // An empty present set tombstones every local row — the mailbox was emptied.
    assert_eq!(page.present, []);
    assert_eq!(page.total, Some(0));
    assert_eq!(page.next_cursor.as_str(), "v1000;n1;g2;r");
}

/// A message from before March.
fn before(uid: u32) -> (u32, &'static str) {
    (uid, "28-Feb-2026")
}

#[tokio::test]
async fn a_windowed_snapshot_starts_at_the_lowest_in_window_uid() {
    // 8 messages (UIDs 1..=8), but only UIDs 5..=8 fall within the sync-depth window.
    // `UID SEARCH SINCE` returns those, so the snapshot starts at UID 5 — older mail is
    // never fetched — and reports the in-window count (4), not the mailbox's 8.
    let select = select_resp("a2", 1000, 9, 8);
    let search = "* SEARCH 5 6 7 8\r\na3 OK SEARCH done\r\n";
    let fetch = fetch_resp("a4", &[5, 6, 7, 8]);
    let server = script(&[GREETING, LOGIN_OK, &select, search, &fetch]);
    let (stream, recorded) = MockStream::recounting_with(server, &[1, 2, 3, 4].map(before));
    let mut conn = Connection::open(stream).await.unwrap();
    conn.login("alice", "pw").await.unwrap();

    let page = sync_page(&mut conn, &inbox(), None, 0, since(3))
        .await
        .unwrap();
    assert_eq!(page.kind, SyncKind::Snapshot);
    assert_eq!(page.total, Some(4));
    assert_eq!(page.changed.len(), 4);
    assert_eq!(page.present.len(), 4);
    let sent = written(&recorded);
    assert!(sent.contains("UID SEARCH SINCE 1-Mar-2026"), "{sent}");
    // The fetch starts at the window floor (5), not UID 1.
    assert!(sent.contains("UID FETCH 5:8"), "{sent}");
}

#[tokio::test]
async fn a_windowed_snapshot_with_no_matches_fetches_nothing() {
    // Nothing in the window → an empty `UID SEARCH` → no `FETCH` at all, but an empty
    // present set still tombstones any stale local rows below the window.
    let select = select_resp("a2", 1000, 9, 8);
    let search = "* SEARCH\r\na3 OK SEARCH done\r\n";
    let server = script(&[GREETING, LOGIN_OK, &select, search]);
    let (stream, recorded) =
        MockStream::recounting_with(server, &[1, 2, 3, 4, 5, 6, 7, 8].map(before));
    let mut conn = Connection::open(stream).await.unwrap();
    conn.login("alice", "pw").await.unwrap();

    let page = sync_page(&mut conn, &inbox(), None, 0, since(6))
        .await
        .unwrap();
    assert_eq!(page.kind, SyncKind::Snapshot);
    assert_eq!(page.changed, []);
    assert_eq!(page.present, []);
    assert_eq!(page.total, Some(0));
    assert_eq!(page.next_cursor.as_str(), "v1000;n9;g2;r");
    assert!(!written(&recorded).contains("UID FETCH"));
}

#[tokio::test]
async fn a_windowed_snapshot_fetches_only_the_in_window_uids_not_the_range() {
    // The in-window UIDs are *scattered* (2, then 50, 51) across a large mailbox — moved or
    // imported mail puts a recent message at a low UID. Fetching the range 2:51 would pull
    // ~50 old messages; the windowed snapshot must fetch ONLY {2, 50, 51}, so `fetched`
    // (3) equals the in-window `total` (3) and the download is bounded to the window.
    let select = select_resp("a2", 1000, 100, 60);
    let search = "* SEARCH 2 50 51\r\na3 OK SEARCH done\r\n";
    let fetch = fetch_resp("a4", &[2, 50, 51]);
    let server = script(&[GREETING, LOGIN_OK, &select, search, &fetch]);
    let outside: Vec<_> = (3..50).chain(52..62).map(before).collect();
    let (stream, recorded) = MockStream::recounting_with(server, &outside);
    let mut conn = Connection::open(stream).await.unwrap();
    conn.login("alice", "pw").await.unwrap();

    let page = sync_page(&mut conn, &inbox(), None, 0, since(3))
        .await
        .unwrap();
    assert_eq!(page.total, Some(3));
    assert_eq!(page.changed.len(), 3); // not the ~50 of the 2:51 range
    let sent = written(&recorded);
    // The exact compacted set — never the spanning range or "from UID 1".
    assert!(sent.contains("UID FETCH 2,50:51"), "{sent}");
    assert!(
        !sent.contains("2:51"),
        "must not fetch the spanning range: {sent}"
    );
}

/// A `SELECT (CONDSTORE)` response, advertising a `HIGHESTMODSEQ` alongside the UID
/// space — what a QRESYNC session opens the mailbox with.
fn select_condstore_resp(
    tag: &str,
    validity: u32,
    uid_next: u32,
    exists: u32,
    modseq: u64,
) -> String {
    format!(
        "* {exists} EXISTS\r\n* OK [UIDVALIDITY {validity}] v\r\n\
         * OK [UIDNEXT {uid_next}] n\r\n* OK [HIGHESTMODSEQ {modseq}] m\r\n\
         {tag} OK [READ-WRITE] done\r\n"
    )
}

#[tokio::test]
async fn a_qresync_delta_reconciles_flag_changes_and_expunges() {
    // Prior cursor carries a modseq baseline (9) and a UIDNEXT of 5; the QRESYNC
    // session opens CONDSTORE (modseq now 20, UIDNEXT 8). The prior UIDNEXT splits the
    // pass: `1:4` is already-synced mail, reconciled as state and carrying the expunged
    // UID 3, and `5:7` is the arrival UID 6, which needs whole-object metadata.
    let select = select_condstore_resp("a2", 1000, 8, 2, 20);
    let state = "* VANISHED (EARLIER) 3\r\n\
         * 1 FETCH (UID 1 FLAGS (\\Seen) MODSEQ (18))\r\n\
         a3 OK UID FETCH completed\r\n";
    let arrivals = fetch_resp("a4", &[6]);
    // 5 and 7 gave nothing, so the server is asked which messages there are.
    let listed = "* SEARCH 1 6\r\na5 OK SEARCH done\r\n";
    let server = script(&[GREETING, LOGIN_OK, &select, state, &arrivals, listed]);
    let (stream, recorded) = MockStream::recounting(server);
    let mut conn = Connection::open(stream).await.unwrap();
    conn.login("alice", "pw").await.unwrap();
    conn.force_enabled("QRESYNC");

    let cursor = SyncState::new("v1000;n5;g2;m9;r");
    let page = sync_page(&mut conn, &inbox(), Some(&cursor), 50, SyncWindow::full())
        .await
        .unwrap();
    // An arrival that gave nothing has the folder listed, which counts up, so it reconciles.
    assert_eq!(page.kind, SyncKind::Snapshot);
    assert_eq!(page.present.len(), 2);
    assert_eq!(page.changed.len(), 1);
    assert_eq!(page.changed[0].id.as_str(), "imap:v1000:u6@INBOX");
    assert_eq!(page.patched.len(), 1);
    assert_eq!(page.patched[0].key.as_str(), "imap:v1000:u1@INBOX");
    assert_eq!(page.removed.len(), 1);
    assert_eq!(page.removed[0].as_str(), "imap:v1000:u3@INBOX");
    // The new modseq baseline rides the cursor forward.
    assert_eq!(page.next_cursor.as_str(), "v1000;n8;g2;m20;r");

    let sent = written(&recorded);
    assert!(sent.contains("SELECT \"INBOX\" (CONDSTORE)"), "{sent}");
    assert!(
        sent.contains("UID FETCH 1:4 (UID FLAGS) (CHANGEDSINCE 9 VANISHED)"),
        "{sent}"
    );
    assert!(
        sent.contains("UID FETCH 5:7 (UID FLAGS INTERNALDATE"),
        "{sent}"
    );
}

#[tokio::test]
async fn a_qresync_snapshot_records_the_modseq_baseline() {
    // A first sync on a QRESYNC session opens CONDSTORE and records HIGHESTMODSEQ, so
    // the *next* sync can run an incremental delta.
    let select = select_condstore_resp("a2", 1000, 4, 3, 12);
    let fetch = fetch_resp("a3", &[1, 2, 3]);
    let server = script(&[GREETING, LOGIN_OK, &select, &fetch]);
    let (stream, recorded) = MockStream::recounting(server);
    let mut conn = Connection::open(stream).await.unwrap();
    conn.login("alice", "pw").await.unwrap();
    conn.force_enabled("QRESYNC");

    let page = sync_page(&mut conn, &inbox(), None, 50, SyncWindow::full())
        .await
        .unwrap();
    assert_eq!(page.kind, SyncKind::Snapshot);
    assert_eq!(page.changed.len(), 3);
    assert_eq!(page.next_cursor.as_str(), "v1000;n4;g2;m12;r");
    assert!(written(&recorded).contains("SELECT \"INBOX\" (CONDSTORE)"));
}

#[tokio::test]
async fn the_first_sync_after_upgrade_re_snapshots_to_establish_the_baseline() {
    // A QRESYNC session inherits a pre-QRESYNC cursor (no `;m`): there is no baseline
    // to run `CHANGEDSINCE` from, and a plain new-arrivals delta would silently skip
    // flag/expunge changes to already-synced mail (then record a modseq that hides the
    // gap forever). So this one pass reads the folder afresh, reconciling the whole mailbox and
    // recording the fresh modseq, and the *next* sync is an incremental delta.
    let select = select_condstore_resp("a2", 1000, 8, 7, 20);
    let fetch = fetch_resp("a3", &[1, 2, 3, 4, 5, 6, 7]);
    let server = script(&[GREETING, LOGIN_OK, &select, &fetch]);
    let (stream, recorded) = MockStream::recounting(server);
    let mut conn = Connection::open(stream).await.unwrap();
    conn.login("alice", "pw").await.unwrap();
    conn.force_enabled("QRESYNC");

    let cursor = SyncState::new("v1000;n5;g2"); // pre-QRESYNC: no modseq
    let page = sync_page(&mut conn, &inbox(), Some(&cursor), 50, SyncWindow::full())
        .await
        .unwrap();
    assert_eq!(
        page.kind,
        SyncKind::Snapshot,
        "re-snapshots to reconcile + establish the modseq baseline"
    );
    assert_eq!(
        page.changed.len(),
        7,
        "the whole mailbox, not just new arrivals"
    );
    assert_eq!(
        page.present.len(),
        7,
        "a snapshot tombstones against the full set"
    );
    assert_eq!(page.next_cursor.as_str(), "v1000;n8;g2;m20;r");
    let sent = written(&recorded);
    assert!(!sent.contains("CHANGEDSINCE"), "no baseline yet: {sent}");
    assert!(
        sent.contains("UID FETCH 1:7"),
        "snapshots from UID 1: {sent}"
    );
}
