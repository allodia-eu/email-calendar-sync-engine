//! A server search over an account's pool: what it sends, and how it reads the answers.
//!
//! Every account here is [`ImapAccount::offline`] over one scripted connection, so the tags run
//! on in order across calls (`a3` first), and a second connection is never available: the
//! lanes a long list would spread over fall back to one.

#![allow(clippy::field_reassign_with_default, clippy::assert_is_empty)]

use std::sync::atomic::Ordering;

use engine_core::{
    error::FailureClass, ids::MailboxId, membership::Memberships, time::UtcDateTime,
};
use engine_provider::MessageDetail;
use engine_search::MailQuery;

use super::*;
use crate::{
    ImapAccount,
    mock::{MockStream, Recorded, script, written},
    transport::Connection,
};

const GREETING: &str = "* OK ready\r\n";
const LOGIN_OK: &str = "a1 OK LOGIN completed\r\n";
const SEARCHABLE: &str = "* CAPABILITY IMAP4rev1 SORT ESORT ESEARCH LITERAL+\r\na2 OK done\r\n";
const SORT: &str = "UID SORT RETURN (ALL) (REVERSE ARRIVAL) UTF-8";

fn id(name: &str) -> MailboxId {
    MailboxId::try_from(name).unwrap()
}

/// What `EXAMINE` answers, under `tag`.
fn examined(tag: &str, validity: u32) -> String {
    format!(
        "* 3 EXISTS\r\n* OK [UIDVALIDITY {validity}] v\r\n* OK [UIDNEXT 9] n\r\n\
         {tag} OK [READ-ONLY] done\r\n"
    )
}

/// An `ESORT` answer under `tag`: `ALL <set>`, or none.
fn sorted(tag: &str, set: &str) -> String {
    let all = if set.is_empty() {
        String::new()
    } else {
        format!(" ALL {set}")
    };
    format!("* ESEARCH (TAG \"{tag}\") UID{all}\r\n{tag} OK sort done\r\n")
}

async fn over(capability: &str, rest: &[&str]) -> (ImapAccount<MockStream>, Recorded) {
    let (account, recorded, _) = counted(capability, rest).await;
    (account, recorded)
}

async fn counted(
    capability: &str,
    rest: &[&str],
) -> (
    ImapAccount<MockStream>,
    Recorded,
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
) {
    let mut server = vec![GREETING, LOGIN_OK, capability];
    server.extend_from_slice(rest);
    let (stream, recorded, writes) = MockStream::counting(script(&server));
    let mut connection = Connection::open(stream).await.unwrap();
    connection.login("alice@example.com", "pw").await.unwrap();
    connection.negotiate().await.unwrap();
    (ImapAccount::offline(connection, None), recorded, writes)
}

#[tokio::test]
async fn a_session_without_what_a_search_needs_offers_none() {
    for capability in [
        "* CAPABILITY IMAP4rev1 ESORT ESEARCH LITERAL+\r\na2 OK done\r\n",
        "* CAPABILITY IMAP4rev1 SORT ESEARCH LITERAL+\r\na2 OK done\r\n",
        "* CAPABILITY IMAP4rev1 SORT ESORT LITERAL+\r\na2 OK done\r\n",
        "* CAPABILITY IMAP4rev1 SORT ESORT ESEARCH\r\na2 OK done\r\n",
    ] {
        let (account, recorded) = over(capability, &[]).await;
        assert!(account.mail_search().is_none(), "{capability}");
        // Asking dials nothing and sends nothing.
        assert!(!written(&recorded).contains("SORT"));
    }
}

#[tokio::test]
async fn either_literal_form_will_do() {
    for capability in [
        "* CAPABILITY IMAP4rev1 SORT ESORT ESEARCH LITERAL+\r\na2 OK done\r\n",
        "* CAPABILITY IMAP4rev1 SORT ESORT ESEARCH LITERAL-\r\na2 OK done\r\n",
    ] {
        let (account, _) = over(capability, &[]).await;
        assert!(account.mail_search().is_some(), "{capability}");
    }
}

#[tokio::test]
async fn a_shared_mail_store_offers_none() {
    let (account, _) = over(SEARCHABLE, &[]).await;
    let shared = account.with_shared_account(
        engine_core::ids::SharedAccountId::try_from("Shared Folders/support@test.local").unwrap(),
    );
    assert!(shared.mail_search().is_none());
}

#[tokio::test]
async fn a_search_examines_the_folder_and_sorts_in_one_write() {
    let (examine, sort) = (examined("a3", 7), sorted("a4", "9,5:7,2"));
    let (account, recorded, writes) = counted(SEARCHABLE, &[&examine, &sort]).await;
    let search = account.mail_search().unwrap();
    let before = writes.load(Ordering::SeqCst);
    let found = search
        .search(&id("INBOX"), &MailQuery::default())
        .await
        .unwrap();
    assert_eq!(found.validity, 7);
    assert_eq!(found.uids, [9, 5, 6, 7, 2]);
    assert_eq!(writes.load(Ordering::SeqCst) - before, 1);
    let sent = written(&recorded);
    assert!(
        sent.ends_with(&format!("a3 EXAMINE \"INBOX\"\r\na4 {SORT} ALL\r\n")),
        "{sent}"
    );
}

#[tokio::test]
async fn no_match_is_no_uids() {
    let (examine, sort) = (examined("a3", 7), sorted("a4", ""));
    let (account, _) = over(SEARCHABLE, &[&examine, &sort]).await;
    let found = account
        .mail_search()
        .unwrap()
        .search(&id("INBOX"), &MailQuery::default())
        .await
        .unwrap();
    assert!(found.uids.is_empty());
}

#[tokio::test]
async fn three_folders_are_one_write_and_each_answer_is_its_folders() {
    // Unsolicited lines between the answers belong to no folder's result.
    let script = [
        examined("a3", 11),
        sorted("a4", "4,3"),
        "* 9 EXISTS\r\n".to_owned(),
        examined("a5", 22),
        sorted("a6", ""),
        examined("a7", 33),
        format!("* 2 FETCH (FLAGS (\\Seen))\r\n{}", sorted("a8", "1:3,9")),
    ];
    let parts: Vec<&str> = script.iter().map(String::as_str).collect();
    let (account, recorded, writes) = counted(SEARCHABLE, &parts).await;
    let search = account.mail_search().unwrap();
    let before = writes.load(Ordering::SeqCst);
    let each = search
        .search_each(&[id("A"), id("B"), id("C d")], &MailQuery::default())
        .await
        .unwrap();
    assert_eq!(writes.load(Ordering::SeqCst) - before, 1);
    let got: Vec<_> = each
        .into_iter()
        .map(|(folder, found)| {
            let found = found.unwrap();
            (folder.as_str().to_owned(), found.validity, found.uids)
        })
        .collect();
    assert_eq!(
        got,
        [
            ("A".to_owned(), 11, vec![4, 3]),
            ("B".to_owned(), 22, vec![]),
            ("C d".to_owned(), 33, vec![1, 2, 3, 9]),
        ]
    );
    let sent = written(&recorded);
    let tail = sent.split("a2 CAPABILITY\r\n").nth(1).unwrap_or_default();
    let expected = format!(
        "a3 EXAMINE \"A\"\r\na4 {SORT} ALL\r\na5 EXAMINE \"B\"\r\na6 {SORT} ALL\r\n\
         a7 EXAMINE \"C d\"\r\na8 {SORT} ALL\r\n"
    );
    assert!(sent.ends_with(&expected), "{sent} / {tail}");
}

#[tokio::test]
async fn a_folder_that_will_not_open_is_its_own_entry() {
    let script = [
        examined("a3", 11),
        sorted("a4", "1"),
        "a5 NO [NONEXISTENT] no such folder\r\na6 BAD no folder is selected\r\n".to_owned(),
        examined("a7", 33),
        sorted("a8", "2"),
    ];
    let parts: Vec<&str> = script.iter().map(String::as_str).collect();
    let (account, _) = over(SEARCHABLE, &parts).await;
    let each = account
        .mail_search()
        .unwrap()
        .search_each(&[id("A"), id("Gone"), id("C")], &MailQuery::default())
        .await
        .unwrap();
    assert_eq!(each[0].1.as_ref().unwrap().uids, [1]);
    let refused = each[1].1.as_ref().unwrap_err();
    assert!(refused.to_string().contains("does not exist"), "{refused}");
    assert_eq!(each[2].1.as_ref().unwrap().uids, [2]);
}

#[tokio::test]
async fn a_folder_that_will_not_be_searched_is_its_own_entry() {
    let script = [
        examined("a3", 11),
        "a4 NO [CANNOT] that search is too much\r\n".to_owned(),
    ];
    let parts: Vec<&str> = script.iter().map(String::as_str).collect();
    let (account, _) = over(SEARCHABLE, &parts).await;
    let each = account
        .mail_search()
        .unwrap()
        .search_each(&[id("A")], &MailQuery::default())
        .await
        .unwrap();
    assert!(each[0].1.is_err());
}

#[tokio::test]
async fn a_dead_connection_fails_the_folders_it_had_left() {
    let (examine, sort) = (examined("a3", 11), sorted("a4", "1"));
    let (account, _) = over(SEARCHABLE, &[&examine, &sort]).await;
    let each = account
        .mail_search()
        .unwrap()
        .search_each(&[id("A"), id("B")], &MailQuery::default())
        .await
        .unwrap();
    // The script ends after the first folder: the second is a failure, not a missing entry.
    assert_eq!(each.len(), 2);
    assert!(each[0].1.is_err() && each[1].1.is_err());
}

#[tokio::test]
async fn forty_folders_go_in_batches_of_twenty() {
    let mut script = Vec::new();
    for n in 0..40 {
        script.push(examined(&format!("a{}", 3 + 2 * n), 5));
        script.push(sorted(&format!("a{}", 4 + 2 * n), &format!("{}", n + 1)));
    }
    let parts: Vec<&str> = script.iter().map(String::as_str).collect();
    let (account, _, writes) = counted(SEARCHABLE, &parts).await;
    let folders: Vec<MailboxId> = (0..40).map(|n| id(&format!("F{n}"))).collect();
    let before = writes.load(Ordering::SeqCst);
    let each = account
        .mail_search()
        .unwrap()
        .search_each(&folders, &MailQuery::default())
        .await
        .unwrap();
    assert_eq!(writes.load(Ordering::SeqCst) - before, 2);
    for (n, (folder, found)) in each.iter().enumerate() {
        assert_eq!(folder, &folders[n]);
        assert_eq!(
            found.as_ref().unwrap().uids,
            [u32::try_from(n + 1).unwrap()]
        );
    }
}

#[tokio::test]
async fn no_folders_ask_nothing() {
    let (account, recorded) = over(SEARCHABLE, &[]).await;
    let each = account
        .mail_search()
        .unwrap()
        .search_each(&[], &MailQuery::default())
        .await
        .unwrap();
    assert!(each.is_empty());
    assert!(!written(&recorded).contains("EXAMINE"));
}

#[tokio::test]
async fn a_query_a_server_cannot_state_sends_nothing() {
    let (account, recorded) = over(SEARCHABLE, &[]).await;
    let mut query = MailQuery::default();
    query.has_attachment = Some(true);
    let err = account
        .mail_search()
        .unwrap()
        .search(&id("INBOX"), &query)
        .await
        .unwrap_err();
    assert_eq!(err.class(), FailureClass::InvalidState);
    assert!(!written(&recorded).contains("EXAMINE"));
}

/// The commands a server would read from `wire`: a line is a command's end unless it ends in a
/// literal's `{n+}`, in which case the next `n` bytes are data and the line goes on.
fn commands_read(wire: &str) -> Vec<String> {
    let bytes = wire.as_bytes();
    let (mut commands, mut current, mut at) = (Vec::new(), String::new(), 0);
    while at < bytes.len() {
        let end = wire[at..].find("\r\n").map_or(bytes.len(), |i| at + i);
        let line = &wire[at..end];
        current.push_str(line);
        at = (end + 2).min(bytes.len());
        let literal = line
            .strip_suffix("+}")
            .and_then(|head| head.rsplit_once('{'))
            .and_then(|(_, n)| n.parse::<usize>().ok());
        if let Some(n) = literal {
            current.push_str(&wire[at..at + n]);
            at += n;
        } else {
            commands.push(core::mem::take(&mut current));
        }
    }
    commands
}

#[tokio::test]
async fn a_term_holding_a_command_is_data_to_the_server() {
    let (examine, sort) = (examined("a3", 7), sorted("a4", ""));
    let (account, recorded) = over(SEARCHABLE, &[&examine, &sort]).await;
    let mut query = MailQuery::default();
    query.text.unscoped = vec![
        "x\r\na9 LOGOUT\r\n".to_owned(),
        "\u{dc}berweisung".to_owned(),
    ];
    account
        .mail_search()
        .unwrap()
        .search(&id("INBOX"), &query)
        .await
        .unwrap();
    let sent = written(&recorded);
    let after = sent
        .split_once("a2 CAPABILITY\r\n")
        .map_or("", |(_, tail)| tail);
    let commands = commands_read(after);
    assert_eq!(commands.len(), 2, "{commands:?}");
    assert!(commands[0].starts_with("a3 EXAMINE"));
    assert!(commands[1].starts_with("a4 UID SORT"), "{commands:?}");
    assert!(commands[1].contains("TEXT {14+}x\r\na9 LOGOUT\r\n TEXT {12+}\u{dc}berweisung"));
    assert!(!commands.iter().any(|command| command.starts_with("a9")));
}

#[tokio::test]
async fn a_search_leaves_the_folder_open_as_its_examine_left_it() {
    // A read at the validity the search reported needs no `EXAMINE` of its own.
    let script = [
        examined("a3", 7),
        sorted("a4", "5"),
        "* 1 FETCH (UID 5 INTERNALDATE \"04-Jun-2024 12:00:00 +0000\")\r\na5 OK done\r\n"
            .to_owned(),
    ];
    let parts: Vec<&str> = script.iter().map(String::as_str).collect();
    let (account, recorded) = over(SEARCHABLE, &parts).await;
    let search = account.mail_search().unwrap();
    let found = search
        .search(&id("INBOX"), &MailQuery::default())
        .await
        .unwrap();
    let arrivals = search
        .arrivals(&id("INBOX"), found.validity, &found.uids)
        .await
        .unwrap();
    assert_eq!(
        arrivals,
        [(5, UtcDateTime::new(2024, 6, 4, 12, 0, 0).unwrap())]
    );
    let sent = written(&recorded);
    assert_eq!(sent.matches("EXAMINE").count(), 1, "{sent}");
    assert!(sent.contains("a5 UID FETCH 5 (UID INTERNALDATE)"), "{sent}");
}

#[tokio::test]
async fn a_read_planned_against_another_validity_asks_for_a_fresh_search() {
    let examine = examined("a3", 8);
    let (account, _) = over(SEARCHABLE, &[&examine]).await;
    let search = account.mail_search().unwrap();
    let err = search.arrivals(&id("INBOX"), 7, &[1]).await.unwrap_err();
    assert_eq!(err.class(), FailureClass::NeedsResync);
}

#[tokio::test]
async fn messages_come_back_in_the_order_asked_with_the_ids_a_sync_gives() {
    let script = [
        examined("a3", 7),
        concat!(
            "* 1 FETCH (UID 3 FLAGS () INTERNALDATE \"01-Jan-2024 12:00:00 +0000\" RFC822.SIZE 10)\r\n",
            "* 2 FETCH (UID 9 FLAGS (\\Flagged) INTERNALDATE \"02-Jan-2024 12:00:00 +0000\" RFC822.SIZE 20)\r\n",
            "a4 OK done\r\n"
        )
        .to_owned(),
    ];
    let parts: Vec<&str> = script.iter().map(String::as_str).collect();
    let (account, recorded) = over(SEARCHABLE, &parts).await;
    let search = account
        .with_message_detail(MessageDetail::Identity)
        .mail_search()
        .unwrap();
    let listed = search.messages(&id("INBOX"), 7, &[9, 3, 9]).await.unwrap();
    let ids: Vec<&str> = listed.iter().map(|m| m.id.key().as_str()).collect();
    assert_eq!(ids, ["imap:v7:u9@INBOX", "imap:v7:u3@INBOX"]);
    assert_eq!(listed[0].mailboxes, Memberships::of_one(id("INBOX")));
    assert_eq!(listed[0].size, Some(20));
    // The two UIDs once each, one set.
    assert!(
        written(&recorded).contains("a4 UID FETCH 3,9 ("),
        "{}",
        written(&recorded)
    );
}

/// Dovecot's rows for a read of UID 1 after another session flagged UIDs 3 and 1.
#[tokio::test]
async fn a_flag_row_nobody_asked_for_is_not_a_message() {
    let examine = examined("a3", 7);
    let answer = concat!(
        "* 1 FETCH (UID 1 FLAGS (\\Flagged) INTERNALDATE \"26-Dec-2026 15:48:33 +0000\" RFC822.SIZE 139)\r\n",
        "* 3 FETCH (UID 3 MODSEQ (5) FLAGS (\\Flagged))\r\n",
        "* 1 FETCH (UID 1 MODSEQ (6) FLAGS (\\Flagged))\r\n",
        "a4 OK Fetch completed.\r\n"
    );
    let (account, _) = over(SEARCHABLE, &[&examine, answer]).await;
    let search = account
        .with_message_detail(MessageDetail::Identity)
        .mail_search()
        .unwrap();
    let listed = search.messages(&id("INBOX"), 7, &[1]).await.unwrap();
    let ids: Vec<&str> = listed.iter().map(|m| m.id.key().as_str()).collect();
    assert_eq!(ids, ["imap:v7:u1@INBOX"]);
}

#[test]
fn folders_are_spread_over_up_to_three_lanes_in_order() {
    assert_eq!([1, 8, 9, 17, 24, 25, 90].map(lanes), [1, 1, 2, 3, 3, 3, 3]);
    let folders: Vec<MailboxId> = (0..10).map(|n| id(&format!("F{n}"))).collect();
    let shares = split(&folders, 3);
    let sizes: Vec<usize> = shares.iter().map(|share| share.len()).collect();
    assert_eq!(sizes, [4, 4, 2]);
    let again: Vec<&MailboxId> = shares.iter().flat_map(|share| share.iter()).collect();
    assert_eq!(again, folders.iter().collect::<Vec<_>>());
    assert_eq!(split(&folders, 1).len(), 1);
}

#[tokio::test]
async fn a_last_examine_that_failed_leaves_nothing_open() {
    // Folder A opens, then B's `EXAMINE` is refused: the server has deselected, so a read of A
    // must open it again.
    let script = [
        examined("a3", 7),
        sorted("a4", "1"),
        "a5 NO [NONEXISTENT] no such folder\r\na6 BAD no folder is selected\r\n".to_owned(),
        examined("a7", 7),
        "* 1 FETCH (UID 1 INTERNALDATE \"04-Jun-2024 12:00:00 +0000\")\r\na8 OK done\r\n"
            .to_owned(),
    ];
    let parts: Vec<&str> = script.iter().map(String::as_str).collect();
    let (account, recorded) = over(SEARCHABLE, &parts).await;
    let search = account.mail_search().unwrap();
    search
        .search_each(&[id("A"), id("B")], &MailQuery::default())
        .await
        .unwrap();
    search.arrivals(&id("A"), 7, &[1]).await.unwrap();
    assert!(
        written(&recorded).contains("a7 EXAMINE \"A\""),
        "{}",
        written(&recorded)
    );
}

#[tokio::test]
async fn a_last_examine_that_would_not_parse_is_not_taken_for_the_one_before() {
    // B's `EXAMINE` completes but names no `UIDVALIDITY`: the server has B open, and A is not.
    let script = [
        examined("a3", 7),
        sorted("a4", "1"),
        "a5 OK [READ-ONLY] done\r\n".to_owned(),
        "a6 OK sorted\r\n".to_owned(),
        examined("a7", 7),
        "* 1 FETCH (UID 1 INTERNALDATE \"04-Jun-2024 12:00:00 +0000\")\r\na8 OK done\r\n"
            .to_owned(),
    ];
    let parts: Vec<&str> = script.iter().map(String::as_str).collect();
    let (account, recorded) = over(SEARCHABLE, &parts).await;
    let search = account.mail_search().unwrap();
    let each = search
        .search_each(&[id("A"), id("B")], &MailQuery::default())
        .await
        .unwrap();
    assert!(each[0].1.is_ok() && each[1].1.is_err());
    search.arrivals(&id("A"), 7, &[1]).await.unwrap();
    assert!(
        written(&recorded).contains("a7 EXAMINE \"A\""),
        "{}",
        written(&recorded)
    );
}
