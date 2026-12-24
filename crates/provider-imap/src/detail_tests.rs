//! Offline tests for `MessageDetail::Identity`: every listing path asks for the identity items
//! only, and the message it builds still carries what the detail promises.

use engine_core::{
    ids::MailboxId,
    mail::{Keyword, Message, SystemKeyword},
    sync::{SyncState, SyncWindow},
};
use engine_provider::{EmailChunk, MessageDetail};
use futures_util::StreamExt;

use crate::{
    mock::{MockStream, Recorded, script, written},
    qresync::{Baseline, delta_page},
    resync::resync_page,
    stream::stream_email,
    transport::Connection,
    transport_search::DatedSearch,
};

const GREETING: &str = "* OK ready\r\n";
const LOGIN_OK: &str = "a1 OK LOGIN ok\r\n";
const IDENTITY_FETCH: &str =
    "UID FETCH {} (UID FLAGS INTERNALDATE RFC822.SIZE BODY.PEEK[HEADER.FIELDS (MESSAGE-ID)])";

fn inbox() -> MailboxId {
    MailboxId::try_from("INBOX").unwrap()
}

async fn logged_in(parts: &[&str]) -> (Connection<MockStream>, Recorded) {
    let (stream, recorded) = MockStream::recounting(script(parts));
    let mut conn = Connection::open(stream).await.unwrap();
    conn.login("alice", "pw").await.unwrap();
    (conn, recorded)
}

fn select_resp(uid_next: u32, exists: u32) -> String {
    format!(
        "* {exists} EXISTS\r\n* OK [UIDVALIDITY 1000] v\r\n\
         * OK [UIDNEXT {uid_next}] n\r\na2 OK [READ-WRITE] done\r\n"
    )
}

/// The rows a server answers the identity items with: no `ENVELOPE`, the `Message-ID` alone in
/// the header section (a literal, as servers send it).
fn identity_resp(tag: &str, uids: &[u32]) -> String {
    use core::fmt::Write as _;
    let mut out = String::new();
    for uid in uids {
        let header = format!("Message-ID: <m{uid}@h>\r\n\r\n");
        write!(
            out,
            "* {uid} FETCH (UID {uid} FLAGS (\\Seen) \
             INTERNALDATE \"18-Mar-2026 10:00:00 +0000\" RFC822.SIZE 10 \
             BODY[HEADER.FIELDS (MESSAGE-ID)] {{{}}}\r\n{header})\r\n",
            header.len()
        )
        .unwrap();
    }
    write!(out, "{tag} OK FETCH done\r\n").unwrap();
    out
}

/// What `Identity` promises is present, and nothing a person wrote is.
fn assert_identity(message: &Message, uid: u32) {
    assert_eq!(message.id.as_str(), format!("imap:v1000:u{uid}@INBOX"));
    assert_eq!(message.envelope.message_id[0].as_str(), format!("m{uid}@h"));
    assert!(message.received_at.is_some());
    assert_eq!(message.size, Some(10));
    assert!(
        message
            .keywords
            .contains(&Keyword::system(SystemKeyword::Seen))
    );
    assert!(message.mailboxes.contains(&inbox()));
    assert_eq!(message.envelope.subject, None);
    assert_eq!(message.envelope.from, Vec::new());
    assert_eq!(message.envelope.to, Vec::new());
}

fn assert_only_identity_items(sent: &str, uids: &str) {
    assert!(sent.contains(&IDENTITY_FETCH.replace("{}", uids)), "{sent}");
    for item in ["ENVELOPE", "BODYSTRUCTURE", "REFERENCES", "CONTENT-TYPE"] {
        assert!(!sent.contains(item), "{item} in {sent}");
    }
}

async fn drain(conn: &mut Connection<MockStream>, cursor: Option<&str>) -> Vec<EmailChunk> {
    let state = cursor.map(SyncState::new);
    let mailbox = inbox();
    let mut stream = Box::pin(stream_email(
        conn,
        None,
        &mailbox,
        state.as_ref(),
        SyncWindow::full(),
        50,
        0,
        MessageDetail::Identity,
        crate::unanswered::Unread::PassedOver,
    ));
    let mut chunks = Vec::new();
    while let Some(item) = stream.next().await {
        chunks.push(item.unwrap());
    }
    chunks
}

#[tokio::test]
async fn a_cold_backfill_asks_for_the_identity_items_and_no_structure() {
    let select = select_resp(3, 2);
    let (mut conn, recorded) =
        logged_in(&[GREETING, LOGIN_OK, &select, &identity_resp("a3", &[1, 2])]).await;

    let chunks = drain(&mut conn, None).await;

    let changed: Vec<&Message> = chunks.iter().flat_map(|c| &c.changed).collect();
    assert_eq!(changed.len(), 2);
    for message in changed {
        let uid = message.id.as_str().split('u').nth(1).unwrap()[..1]
            .parse()
            .unwrap();
        assert_identity(message, uid);
    }
    // The header section names no `Content-Type`, which under `Full` would leave a row open
    // for `BODYSTRUCTURE`; under `Identity` no row is open, so no second command follows.
    assert_only_identity_items(&written(&recorded), "1:2");
}

#[tokio::test]
async fn a_reset_snapshot_through_the_page_path_asks_for_the_identity_items() {
    let select = select_resp(3, 2);
    let (mut conn, recorded) =
        logged_in(&[GREETING, LOGIN_OK, &select, &identity_resp("a3", &[1, 2])]).await;

    let chunks = drain(&mut conn, Some("v999;n50;g1")).await;

    let changed: usize = chunks.iter().map(|c| c.changed.len()).sum();
    assert_eq!(changed, 2);
    assert_only_identity_items(&written(&recorded), "1:2");
}

#[tokio::test]
async fn a_delta_without_qresync_takes_identity_arrivals_and_drops_a_flag_only_row() {
    // UIDNEXT 3 -> 5: UIDs 3 and 4 arrived. The server also interleaves a flag-only row.
    let select = select_resp(5, 4);
    let flags = "* 1 FETCH (FLAGS (\\Seen) UID 1)\r\n* 2 FETCH (FLAGS () UID 2)\r\na3 OK FETCH completed\r\n";
    let arrivals = format!(
        "* 9 FETCH (UID 2 FLAGS (\\Seen))\r\n{}",
        identity_resp("a4", &[3, 4])
    );
    let (mut conn, recorded) = logged_in(&[GREETING, LOGIN_OK, &select, flags, &arrivals]).await;

    let chunks = drain(&mut conn, Some("v1000;n3;g1")).await;

    let changed: Vec<&Message> = chunks.iter().flat_map(|c| &c.changed).collect();
    assert_eq!(changed.len(), 2, "the flag-only row is not a message");
    assert_identity(changed[0], 4);
    assert_only_identity_items(
        &written(&recorded).replace("UID FETCH 1:2 (UID FLAGS)", ""),
        "3:4",
    );
}

#[tokio::test]
async fn a_resync_page_takes_identity_arrivals_and_drops_a_flag_only_row() {
    let flags = "* 1 FETCH (UID 2 FLAGS ())\r\na2 OK FETCH completed\r\n";
    let arrivals = format!(
        "* 9 FETCH (UID 2 FLAGS (\\Seen))\r\n{}",
        identity_resp("a3", &[3])
    );
    let listed = "* SEARCH 2 3\r\na4 OK SEARCH completed\r\n";
    let (mut conn, recorded) = logged_in(&[
        GREETING,
        LOGIN_OK,
        &select_resp(4, 2),
        flags,
        &arrivals,
        listed,
    ])
    .await;
    conn.select("INBOX").await.unwrap();

    let page = resync_page(
        &mut conn,
        &inbox(),
        1000,
        3,
        4,
        None,
        DatedSearch::default(),
        0,
        MessageDetail::Identity,
    )
    .await
    .unwrap();

    assert_eq!(page.changed.len(), 1);
    assert_identity(&page.changed[0], 3);
    assert!(written(&recorded).contains(&IDENTITY_FETCH.replace("{}", "3:3")));
}

#[tokio::test]
async fn a_qresync_delta_takes_identity_arrivals_and_routes_a_flag_only_row_to_patched() {
    let state = "a2 OK UID FETCH completed\r\n";
    let arrivals = format!(
        "* 8 FETCH (UID 11 FLAGS (\\Seen) MODSEQ (50))\r\n{}",
        identity_resp("a3", &[12])
    );
    let listed = "* SEARCH 12\r\na4 OK SEARCH completed\r\n";
    let (mut conn, recorded) = logged_in(&[
        GREETING,
        LOGIN_OK,
        &select_resp(13, 1),
        state,
        &arrivals,
        listed,
    ])
    .await;
    conn.select("INBOX").await.unwrap();

    let page = delta_page(
        &mut conn,
        &inbox(),
        1000,
        Baseline {
            modseq: 40,
            synced_below: 10,
            reconciled: true,
        },
        13,
        None,
        DatedSearch::default(),
        MessageDetail::Identity,
    )
    .await
    .unwrap();

    assert_eq!(page.changed.len(), 1);
    assert_identity(&page.changed[0], 12);
    assert_eq!(page.patched.len(), 1);
    assert!(written(&recorded).contains(&IDENTITY_FETCH.replace("{}", "10:12")));
    assert!(!written(&recorded).contains("ENVELOPE"));
}
