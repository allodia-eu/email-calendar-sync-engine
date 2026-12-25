//! What a store holds after a backfill was interrupted and resumed on a QRESYNC server: the
//! backfill lists only part of the folder in each pass, and the deltas after it name only what
//! was expunged since it began.

use core::{fmt::Write as _, time::Duration};

use engine_core::ids::{AccountId, MailboxId};
use engine_provider::Provider;
use engine_store::{ManualClock, StoreRead, WorkerId};
use engine_sync::{IgnoreCommits, MailSyncReport, StreamTuning, sync_mail};
use store_sqlite::SqliteStore;

use crate::{
    ImapProvider,
    mock::{MockStream, Recorded, script, written},
    transport::Connection,
};

/// The answers every pass starts with: greeting, sign-in, folder list.
const OPENING: [&str; 3] = [
    "* OK ready\r\n",
    "a1 OK LOGIN ok\r\n",
    "* LIST (\\HasNoChildren) \"/\" \"INBOX\"\r\n\
     * STATUS \"INBOX\" (UNSEEN 0)\r\na2 OK LIST done\r\n",
];

fn select(exists: u32, modseq: u64) -> String {
    format!(
        "* {exists} EXISTS\r\n* OK [UIDVALIDITY 100] v\r\n* OK [UIDNEXT 5] n\r\n\
         * OK [HIGHESTMODSEQ {modseq}] m\r\na3 OK [READ-WRITE] done\r\n"
    )
}

fn messages(tag: &str, uids: &[u32]) -> String {
    let mut out = String::new();
    for uid in uids {
        write!(
            out,
            "* {uid} FETCH (UID {uid} FLAGS () INTERNALDATE \"18-Mar-2026 10:00:00 +0000\" \
             RFC822.SIZE 20 ENVELOPE (NIL \"s{uid}\" NIL NIL NIL NIL NIL NIL NIL \
             \"<m{uid}@test.local>\") \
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

fn account() -> AccountId {
    AccountId::try_from("imap-acct").unwrap()
}

/// One pass over a QRESYNC session of its own, two messages a group, answered by `replies` and
/// then cut off. `others` are the messages held that no reply is about.
async fn pass(
    store: &SqliteStore<ManualClock>,
    replies: &[&str],
    others: &[(u32, &str)],
) -> (MailSyncReport, Recorded, Vec<String>) {
    let mut server = OPENING.to_vec();
    server.extend_from_slice(replies);
    let (stream, recorded) = MockStream::recounting_with(script(&server), others);
    let mut conn = Connection::open(stream).await.unwrap();
    conn.login("alice", "pw").await.unwrap();
    conn.negotiated = crate::capability::Negotiated::from_capabilities(&["LIST-STATUS".to_owned()]);
    conn.force_enabled("QRESYNC");
    let provider = ImapProvider::with_connection(conn, inbox());
    let report = sync_mail(
        core::slice::from_ref(&provider),
        store,
        &account(),
        WorkerId::new("imap"),
        Duration::from_mins(5),
        StreamTuning::new(2, 0),
        &IgnoreCommits,
    )
    .await;
    let mut held: Vec<String> = store
        .object_keys(&provider.email_scope(&account()))
        .await
        .unwrap()
        .iter()
        .map(|key| key.as_str().to_owned())
        .collect();
    held.sort();
    (report, recorded, held)
}

fn keys(uids: &[u32]) -> Vec<String> {
    uids.iter()
        .map(|uid| format!("imap:v100:u{uid}@INBOX"))
        .collect()
}

#[tokio::test]
async fn mail_expunged_before_a_resumed_backfill_began_leaves_the_store() {
    let store =
        SqliteStore::open_in_memory(ManualClock::new("2026-06-08T00:00:00Z".parse().unwrap()))
            .expect("store");
    let (_, _, held) = pass(
        &store,
        &[
            &select(4, 10),
            &messages("a4", &[3, 4]),
            &messages("a5", &[1, 2]),
        ],
        &[],
    )
    .await;
    assert_eq!(held, keys(&[1, 2, 3, 4]));

    // The cursor is lost and the rows stay; UID 2 is then expunged by another client.
    let scope = ImapProvider::with_connection(
        Connection::open(MockStream::recounting(script(&["* OK ready\r\n"])).0)
            .await
            .unwrap(),
        inbox(),
    )
    .email_scope(&account());
    store.clear_scope_cursor(&scope).await.unwrap();

    // The backfill commits its first group, and the connection drops.
    let (cut, _, held) = pass(&store, &[&select(3, 20), &messages("a4", &[3, 4])], &[]).await;
    assert!(!cut.is_ok(), "the pass was cut off");
    assert_eq!(held, keys(&[1, 2, 3, 4]));

    // Resumed, it reads the rest and concludes nothing about what is gone.
    let gone = "* SEARCH 1\r\na5 OK UID SEARCH completed\r\n";
    let (resumed, _, held) = pass(
        &store,
        &[&select(3, 20), &messages("a4", &[1]), gone],
        &[(3, "18-Mar-2026"), (4, "18-Mar-2026")],
    )
    .await;
    assert!(resumed.is_ok(), "{resumed:?}");
    assert_eq!(resumed.tombstoned(), 0);
    assert_eq!(held, keys(&[1, 2, 3, 4]));

    // Nothing changed since the backfill began, so the server names nothing. The pass lists the
    // folder once, and the expunged message goes, and only that one.
    let (reconciled, recorded, held) = pass(
        &store,
        &[
            &select(3, 20),
            "a4 OK UID FETCH completed\r\n",
            "* SEARCH 1 3 4\r\na5 OK UID SEARCH completed\r\n",
        ],
        &[],
    )
    .await;
    assert!(reconciled.is_ok(), "{reconciled:?}");
    assert_eq!(held, keys(&[1, 3, 4]));
    assert_eq!(reconciled.tombstoned(), 1);
    assert_eq!(reconciled.upserted(), 0, "nothing is fetched again");
    let sent = written(&recorded);
    assert!(sent.contains(" UID SEARCH ALL\r\n"), "{sent}");

    // The folder is reconciled, so the next pass is the delta alone.
    let (settled, recorded, held) = pass(
        &store,
        &[&select(3, 20), "a4 OK UID FETCH completed\r\n"],
        &[],
    )
    .await;
    assert!(settled.is_ok(), "{settled:?}");
    assert_eq!(held, keys(&[1, 3, 4]));
    assert!(!written(&recorded).contains("SEARCH"));
}
