//! What waiting changes to one message leave behind on a server that gives a moved message a new
//! UID, and answers `OK` to a UID command naming a message the folder no longer holds (RFC 9051
//! §6.4.9): through a real session, the pool and the outbox's drain.

use core::time::Duration;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex, OnceLock},
};

use engine_core::{
    error::FailureClass,
    ids::{AccountId, MailboxId, ProviderKey},
    write::{IdempotencyKey, PendingOp, PendingOpKind, ResourceKey},
};
use engine_provider::{MailEdit, MessageReport, Provider, ReportVerdict};
use engine_store::{ManualClock, Store, StoreRead, WorkerId};
use engine_sync::{DrainOutcome, DrainReport, drain_outbox, queue_mail_edit};
use store_sqlite::SqliteStore;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, duplex};

use crate::{
    ImapProvider,
    mail::message_key,
    pool::{Dial, ImapPool},
    transport::Connection,
};

/// The server's folders: each message by its UID, with its flags.
type Folders = BTreeMap<String, BTreeMap<u32, BTreeSet<String>>>;

type Server = Arc<Mutex<Folders>>;

fn holding(folders: &[(&str, &[u32])]) -> Server {
    let message = |uid: &u32| (*uid, BTreeSet::new());
    Arc::new(Mutex::new(
        folders
            .iter()
            .map(|(name, uids)| ((*name).to_owned(), uids.iter().map(message).collect()))
            .collect(),
    ))
}

/// Where the messages are, with their flags.
fn held(server: &Server) -> Vec<(String, Vec<String>)> {
    let mut found = Vec::new();
    for (folder, messages) in &*server.lock().unwrap() {
        for flags in messages.values() {
            found.push((folder.clone(), flags.iter().cloned().collect()));
        }
    }
    found
}

/// Carries `command` out in the folder `open` and returns the untagged lines of the answer.
fn carry_out(folders: &mut Folders, open: &mut String, command: &str) -> String {
    let words: Vec<&str> = command.split(' ').collect();
    match words[..] {
        ["CAPABILITY"] => "* CAPABILITY IMAP4rev1 MOVE UIDPLUS\r\n".to_owned(),
        ["SELECT" | "EXAMINE", folder] => {
            folder.trim_matches('"').clone_into(open);
            format!(
                "* {} EXISTS\r\n* OK [PERMANENTFLAGS (\\*)] all\r\n* OK [UIDVALIDITY 7] v\r\n",
                folders[open].len()
            )
        }
        ["UID", "STORE", uid, sign, ..] => {
            let (_, flags) = command.split_once('(').unwrap();
            let flags = flags.trim_end_matches(')').split(' ').map(str::to_owned);
            if let Some(held) = folders
                .get_mut(open)
                .unwrap()
                .get_mut(&uid.parse().unwrap())
            {
                for flag in flags {
                    if sign.starts_with('+') {
                        held.insert(flag);
                    } else {
                        held.remove(&flag);
                    }
                }
            }
            String::new()
        }
        ["UID", "MOVE", uid, to] => {
            let from = folders.get_mut(open).unwrap();
            if let Some(message) = from.remove(&uid.parse().unwrap()) {
                let to = folders.get_mut(to.trim_matches('"')).unwrap();
                let next = to.keys().last().map_or(100, |last| last + 1);
                to.insert(next, message);
            }
            String::new()
        }
        ["UID", "EXPUNGE", uid] => {
            folders.get_mut(open).unwrap().remove(&uid.parse().unwrap());
            String::new()
        }
        ["UID", "SEARCH", "UID", uid] => {
            let held = folders[open].contains_key(&uid.parse().unwrap());
            format!("* SEARCH {}\r\n", if held { uid } else { "" })
        }
        _ => String::new(),
    }
}

async fn serve(stream: DuplexStream, server: Server) -> std::io::Result<()> {
    let mut stream = BufReader::new(stream);
    stream.write_all(b"* OK ready\r\n").await?;
    let mut open = String::new();
    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).await? == 0 {
            return Ok(());
        }
        let (tag, command) = line.trim_end().split_once(' ').unwrap();
        let said = carry_out(&mut server.lock().unwrap(), &mut open, command);
        stream
            .write_all(format!("{said}{tag} OK done\r\n").as_bytes())
            .await?;
    }
}

fn provider(server: &Server) -> ImapProvider<DuplexStream> {
    let server = Arc::clone(server);
    let dial: Dial<DuplexStream> = Arc::new(move || {
        let (client, stream) = duplex(64 * 1024);
        tokio::spawn(serve(stream, Arc::clone(&server)));
        Box::pin(async move {
            let mut connection = Connection::open(client).await?;
            connection.negotiate().await?;
            Ok(connection)
        })
    });
    let (unused, _) = duplex(1);
    let mut provider = ImapProvider::with_connection(Connection::resume(unused), mailbox("INBOX"));
    provider.pool = ImapPool::new(dial, 2, Duration::ZERO);
    provider.namespaces = Arc::new(OnceLock::new());
    provider
}

fn mailbox(id: &str) -> MailboxId {
    MailboxId::try_from(id).unwrap()
}

fn target() -> ProviderKey {
    message_key("INBOX", 7, 1)
}

fn account() -> AccountId {
    AccountId::try_from("acct").unwrap()
}

/// Queues `edits` and drains them.
async fn drained(server: &Server, edits: &[MailEdit]) -> DrainReport {
    let clock = ManualClock::new("2026-01-02T03:04:05Z".parse().unwrap());
    let store = SqliteStore::open_in_memory(clock).unwrap();
    for (n, edit) in edits.iter().enumerate() {
        queue_mail_edit(&store, &account(), &n.to_string(), edit)
            .await
            .unwrap();
    }
    let ttl = Duration::from_mins(5);
    let worker = WorkerId::new("w");
    let report = drain_outbox(&provider(server), &store, &account(), worker, ttl)
        .await
        .unwrap();
    assert_eq!(store.list_pending_ops(account()).await.unwrap(), []);
    report
}

#[tokio::test]
async fn a_message_moved_twice_while_offline_is_where_it_was_last_moved() {
    let server = holding(&[("INBOX", &[1]), ("One", &[]), ("Two", &[])]);
    let to = |folder: &str| MailEdit::move_from(target(), mailbox("INBOX"), mailbox(folder));
    let report = drained(&server, &[to("One"), to("Two")]).await;
    assert_eq!(report.delivered(), 1, "{report:?}");
    assert_eq!(held(&server), [("Two".to_owned(), vec![])]);
}

#[tokio::test]
async fn a_message_moved_and_then_read_while_offline_arrives_read() {
    let server = holding(&[("INBOX", &[1]), ("One", &[])]);
    let edits = [
        MailEdit::move_to(target(), mailbox("One")),
        MailEdit::mark_seen(target(), true),
    ];
    let report = drained(&server, &edits).await;
    assert_eq!(report.delivered(), 2, "{report:?}");
    let read = vec!["\\Seen".to_owned()];
    assert_eq!(held(&server), [("One".to_owned(), read)]);
}

/// The folder no longer holds the message: another client moved it. Nothing was done, and every
/// change says so.
#[tokio::test]
async fn a_change_to_a_message_that_has_left_is_a_conflict() {
    let mut wrong = Vec::new();
    for edit in [
        MailEdit::mark_seen(target(), true),
        MailEdit::mark_seen(target(), false),
        MailEdit::move_to(target(), mailbox("One")),
        MailEdit::delete(target()),
    ] {
        let server = holding(&[("INBOX", &[2]), ("One", &[])]);
        let report = drained(&server, std::slice::from_ref(&edit)).await;
        let conflict = DrainOutcome::Failed {
            class: FailureClass::Conflict,
        };
        if report.attempted[0].outcome != conflict {
            wrong.push(format!("{edit:?}: {:?}", report.attempted[0].outcome));
        }
        assert_eq!(held(&server), [("INBOX".to_owned(), vec![])]);
    }
    let server = holding(&[("INBOX", &[2]), ("One", &[])]);
    let report = MessageReport::new(target(), ReportVerdict::Junk, mailbox("One"));
    let answer = provider(&server).report_message(&account(), &report).await;
    if !matches!(&answer, Err(err) if err.class() == FailureClass::Conflict) {
        wrong.push(format!("report: {answer:?}"));
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Junk, then not junk: the message is not left in Junk.
#[tokio::test]
async fn junk_taken_back_while_offline_leaves_the_message_out_of_junk() {
    let server = holding(&[("INBOX", &[1]), ("Junk", &[])]);
    let clock = ManualClock::new("2026-01-02T03:04:05Z".parse().unwrap());
    let store = SqliteStore::open_in_memory(clock).unwrap();
    for (id, verdict, destination) in [
        ("junk", ReportVerdict::Junk, "Junk"),
        ("not junk", ReportVerdict::NotJunk, "INBOX"),
    ] {
        let report = MessageReport::new(target(), verdict, mailbox(destination));
        let op = PendingOp::new(
            IdempotencyKey::new(id).unwrap(),
            PendingOpKind::MailReport,
            ResourceKey::new(format!("mail:{}", target().as_str())).unwrap(),
            serde_json::to_value(report).unwrap(),
        );
        store.enqueue_pending_op(account(), op).await.unwrap();
    }
    let ttl = Duration::from_mins(5);
    drain_outbox(
        &provider(&server),
        &store,
        &account(),
        WorkerId::new("w"),
        ttl,
    )
    .await
    .unwrap();
    let kept = vec!["$NotJunk".to_owned()];
    assert_eq!(held(&server), [("INBOX".to_owned(), kept)]);
}
