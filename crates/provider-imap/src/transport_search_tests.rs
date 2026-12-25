//! A window search on a server that cuts a search off at its message limit, shaped like
//! Yahoo's: the newest matches by date, a plain `OK`, and nothing to say there were more.
//! The limit is 3 here so the cut is visible in a few lines.

use super::DatedSearch;
use crate::{
    capability::Negotiated,
    error::ImapError,
    mock::{MockStream, script, written},
    transport::Connection,
    transport_command::imap_day,
};

fn since(day: &str) -> DatedSearch<'_> {
    DatedSearch {
        since: Some(day),
        ..DatedSearch::default()
    }
}

#[test]
fn a_day_is_read_from_a_search_date_and_from_an_internaldate() {
    let day = imap_day("1-Jul-2026").unwrap();
    assert_eq!(imap_day(" 1-Jul-2026 23:59:59 -1200"), Some(day));
    assert_eq!(imap_day("01-JUL-2026 00:00:00 +1400"), Some(day));
    assert_eq!(imap_day("31-Jun-2026"), None);
    assert_eq!(imap_day("garbage"), None);
}

async fn searched(capabilities: &[&str], exists: u32, replies: &[&str]) -> (Vec<u32>, String) {
    searched_beside(&[], capabilities, exists, replies).await
}

/// The window of a mailbox of `exists` messages, up to UID 5, `june` among them from before it.
async fn searched_beside(
    june: &[u32],
    capabilities: &[&str],
    exists: u32,
    replies: &[&str],
) -> (Vec<u32>, String) {
    let select = format!(
        "* {exists} EXISTS\r\n* OK [UIDVALIDITY 7] v\r\n* OK [UIDNEXT 6] n\r\na1 OK done\r\n"
    );
    let mut server = vec!["* OK ready\r\n", select.as_str()];
    server.extend_from_slice(replies);
    let june: Vec<_> = june.iter().map(|&uid| (uid, "30-Jun-2026")).collect();
    let (stream, recorded) = MockStream::recounting_with(script(&server), &june);
    let mut conn = Connection::open(stream).await.unwrap();
    let capabilities: Vec<String> = capabilities.iter().map(|&c| c.to_owned()).collect();
    conn.negotiated = Negotiated::from_capabilities(&capabilities);
    conn.select("INBOX").await.unwrap();
    let found = conn.list_counted(since("1-Jul-2026")).await.unwrap();
    assert!(found.proof.is_some(), "{}", written(&recorded));
    let uids: Vec<u32> = found.uids.into_iter().collect();
    (uids, written(&recorded))
}

fn dated(tag: &str, rows: &[(u32, &str)]) -> String {
    use core::fmt::Write as _;
    let mut out = String::new();
    for (uid, date) in rows {
        write!(out, "* {uid} FETCH (UID {uid} INTERNALDATE \"{date}\")\r\n").unwrap();
    }
    write!(out, "{tag} OK done\r\n").unwrap();
    out
}

#[tokio::test]
async fn a_window_above_the_limit_is_decided_by_each_messages_date() {
    // Four of five messages are in the window.
    let first = dated(
        "a3",
        &[
            (1, "30-Jun-2026 23:00:00 +0000"),
            (2, " 1-Jul-2026 00:30:00 +0200"),
            (3, "15-Aug-2026 09:00:00 +0000"),
        ],
    );
    let second = dated(
        "a4",
        &[
            (4, "2-Sep-2026 09:00:00 +0000"),
            (5, "3-Sep-2026 09:00:00 +0000"),
        ],
    );
    let (uids, sent) = searched(&["MESSAGELIMIT=3"], 5, &[&first, &second]).await;

    assert_eq!(uids, [2, 3, 4, 5]);
    assert!(
        sent.contains("a2 UID FETCH 1:3 (UID INTERNALDATE)\r\n"),
        "{sent}"
    );
    assert!(
        sent.contains("a3 UID FETCH 4:5 (UID INTERNALDATE)\r\n"),
        "{sent}"
    );
}

/// A band's bound on the UIDs holds above the limit too, and no search is sent, which one arrival
/// more would have cut unseen.
#[tokio::test]
async fn a_band_at_the_limit_is_decided_by_date_and_uid() {
    let (june, july) = ("15-Jun-2026 09:00:00 +0000", " 1-Jul-2026 09:00:00 +0000");
    let select = "* 3 EXISTS\r\n* OK [UIDVALIDITY 7] v\r\n* OK [UIDNEXT 4] n\r\na1 OK done\r\n";
    let rows = dated("a2", &[(1, june), (2, july), (3, july)]);
    let (stream, recorded) = MockStream::recounting(script(&["* OK ready\r\n", select, &rows]));
    let mut conn = Connection::open(stream).await.unwrap();
    conn.negotiated = Negotiated::from_capabilities(&["MESSAGELIMIT=3".to_owned()]);
    conn.select("INBOX").await.unwrap();
    let below = DatedSearch {
        highest: Some(2),
        ..since("1-Jul-2026")
    };
    let found = conn.list_counted(below).await.unwrap();
    assert_eq!(found.uids, [2].into());
    assert!(found.proof.is_some());
    assert!(!written(&recorded).contains("SEARCH"));
}

#[tokio::test]
async fn a_server_stating_no_limit_is_taken_at_its_count() {
    let (uids, sent) = searched_beside(
        &[1],
        &["IMAP4rev1"],
        5,
        &["* SEARCH 2 3 4 5\r\na2 OK done\r\n"],
    )
    .await;
    assert_eq!(uids, [2, 3, 4, 5]);
    assert!(!sent.contains("FETCH"), "{sent}");
}

#[tokio::test]
async fn with_partial_the_dates_are_paged_by_message_count_not_by_uid() {
    // UIDs 1, 2, 4 and 5: the first page holds three messages across four UIDs, and the
    // second starts above the highest of them.
    let first = dated(
        "a3",
        &[
            (1, "30-Jun-2026 23:00:00 +0000"),
            (2, "1-Jul-2026 00:30:00 +0200"),
            (4, "2-Sep-2026 09:00:00 +0000"),
        ],
    );
    let second = dated("a4", &[(5, "3-Sep-2026 09:00:00 +0000")]);
    let (uids, sent) = searched(&["MESSAGELIMIT=3", "PARTIAL"], 4, &[&first, &second]).await;

    assert_eq!(uids, [2, 4, 5]);
    assert!(
        sent.contains("a2 UID FETCH 1:* (UID INTERNALDATE) (PARTIAL 1:3)\r\n"),
        "{sent}"
    );
    assert!(
        sent.contains("a3 UID FETCH 5:* (UID INTERNALDATE) (PARTIAL 1:3)\r\n"),
        "{sent}"
    );
}

/// A fourth message was expunged meanwhile, so `5:*` past the highest UID names UID 4 again, which
/// ends the paging. The messages are short of what the folder stated.
#[tokio::test]
async fn a_full_last_page_ends_on_the_highest_message_named_again() {
    let july = "1-Jul-2026 00:00:00 +0000";
    let first = dated("a2", &[(1, july), (2, july), (4, july)]);
    let second = dated("a3", &[(4, july)]);
    let select = "* 4 EXISTS\r\n* OK [UIDVALIDITY 7] v\r\n* OK [UIDNEXT 6] n\r\na1 OK done\r\n";
    let server = script(&["* OK ready\r\n", select, &first, &second]);
    let mut conn = Connection::open(MockStream::recounting(server).0)
        .await
        .unwrap();
    conn.negotiated =
        Negotiated::from_capabilities(&["MESSAGELIMIT=3".to_owned(), "PARTIAL".to_owned()]);
    conn.select("INBOX").await.unwrap();
    let found = conn.list_counted(since("1-Jul-2026")).await.unwrap();
    assert_eq!(found.uids, [1, 2, 4].into());
    assert!(found.proof.is_none());
}

#[tokio::test]
async fn a_search_cut_off_at_a_limit_nobody_stated_is_refused_not_taken_for_the_whole() {
    let select = "* 5 EXISTS\r\n* OK [UIDVALIDITY 7] v\r\n* OK [UIDNEXT 6] n\r\na1 OK done\r\n";
    let cut = "* SEARCH 5\r\na2 OK [MESSAGELIMIT 3 3] partial results\r\n";
    let (stream, _) = MockStream::recounting(script(&["* OK ready\r\n", select, cut]));
    let mut conn = Connection::open(stream).await.unwrap();
    conn.select("INBOX").await.unwrap();
    assert!(conn.list_counted(since("1-Jul-2026")).await.is_err());
}

/// A delta stores a message whose arrival nobody can read, so a window must list it too, or the
/// pass that lists the window would remove the copy held.
#[tokio::test]
async fn a_message_whose_date_cannot_be_read_is_in_the_window() {
    let first = dated(
        "a2",
        &[
            (1, "30-Jun-2026 23:00:00 +0000"),
            (2, "garbage"),
            (4, "2-Sep-2026 09:00:00 +0000"),
        ],
    );
    let undated = "* 5 FETCH (UID 5 FLAGS ())\r\na3 OK done\r\n";
    let limited = ["MESSAGELIMIT=3", "PARTIAL"];
    let (uids, _) = searched(&limited, 4, &[&first, undated]).await;
    assert_eq!(uids, [2, 4, 5]);
}

#[tokio::test]
async fn an_empty_window_is_not_mistaken_for_a_cut_off_one() {
    let (uids, sent) = searched_beside(
        &[1, 2, 3, 4, 5],
        &["MESSAGELIMIT=6", "PARTIAL"],
        5,
        &["* SEARCH\r\na2 OK done\r\n"],
    )
    .await;
    assert_eq!(uids, [] as [u32; 0]);
    assert!(!sent.contains("FETCH"), "{sent}");
}

#[test]
fn a_dated_search_names_only_the_bounds_it_has() {
    assert_eq!(DatedSearch::default().criteria(), "ALL");
    let band = DatedSearch {
        since: None,
        before: Some("2-Apr-2026"),
        highest: Some(39),
    };
    assert_eq!(band.criteria(), "UID 1:39 BEFORE 2-Apr-2026");
    assert_eq!(band.outside(), "OR NOT UID 1:39 SINCE 2-Apr-2026");
    assert!(
        !band.names(1, None),
        "a message nobody can date is in the window before the band"
    );
    let window = DatedSearch {
        since: Some("1-Jul-2026"),
        ..DatedSearch::default()
    };
    assert_eq!(window.outside(), "BEFORE 1-Jul-2026");
    let both = DatedSearch {
        since: Some("1-Jul-2025"),
        ..band
    };
    assert_eq!(
        both.outside(),
        "OR NOT UID 1:39 OR BEFORE 1-Jul-2025 SINCE 2-Apr-2026"
    );
    for unreadable in [None, Some("garbage"), Some("31-Jun-2026 00:00:00 +0000")] {
        assert!(window.names(1, unreadable), "{unreadable:?}");
        assert!(!band.names(1, unreadable), "{unreadable:?}");
    }
    assert!(band.names(39, Some("1-Apr-2026 23:00:00 +0000")));
    assert!(!band.names(40, Some("1-Apr-2026 23:00:00 +0000")));
}

/// A page of dates the server cut, or read under another numbering, decides nothing.
#[tokio::test]
async fn a_page_of_dates_that_is_not_the_folders_whole_page_is_refused() {
    let select = "* 5 EXISTS\r\n* OK [UIDVALIDITY 7] v\r\n* OK [UIDNEXT 6] n\r\na1 OK done\r\n";
    let row = "* 1 FETCH (UID 1 INTERNALDATE \"2-Jul-2026 09:00:00 +0000\")\r\n";
    for (page, renumbered) in [
        ("* OK [UIDVALIDITY 8] moved\r\na3 OK done\r\n", true),
        ("a3 OK [MESSAGELIMIT 3 1] partial\r\n", false),
    ] {
        let page = [row, page].concat();
        let (stream, _) = MockStream::recounting(script(&["* OK ready\r\n", select, &page]));
        let mut conn = Connection::open(stream).await.unwrap();
        conn.negotiated =
            Negotiated::from_capabilities(&["MESSAGELIMIT=3".to_owned(), "PARTIAL".to_owned()]);
        conn.select("INBOX").await.unwrap();
        let failed = conn.list_counted(since("1-Jul-2026")).await.unwrap_err();
        assert_eq!(
            matches!(failed, ImapError::Renumbered),
            renumbered,
            "{failed}"
        );
    }
}
