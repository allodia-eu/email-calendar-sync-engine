//! What a mail write becomes when the server made it and its answer was lost, cut short, or is no
//! answer to it at all: through a real session, the pool and the outbox's drain, counting the
//! changing commands that reached the server, with another client changing the same thing before
//! the next drain.

use core::time::Duration;
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex, OnceLock},
};

use engine_core::{
    ids::{AccountId, MailboxId, MessageIdHeader, ProviderKey},
    mail::{EmailAddress, Keyword, LabelId, MessageMetadata, SystemKeyword},
    write::{IdempotencyKey, PendingOp, PendingOpId, PendingOpKind, ResourceKey},
};
use engine_provider::{Draft, LabelChange, MailEdit, MessageReport, ReportVerdict};
use engine_store::{ManualClock, PendingOpState, Store, StoreRead, WorkerId};
use engine_sync::{DraftPut, DrainOutcome, MailboxChange, MailboxPlace, drain_outbox};
use serde_json::Value;
use store_sqlite::SqliteStore;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream, duplex};

use crate::{
    ImapProvider,
    mail::message_key,
    pool::{Dial, ImapPool},
    transport::Connection,
};

const TTL: Duration = Duration::from_mins(5);

/// One verb of the mail surface: the op a host queues.
struct Verb {
    name: &'static str,
    kind: PendingOpKind,
    payload: Value,
}

fn verb(name: &'static str, kind: PendingOpKind, payload: &impl serde::Serialize) -> Verb {
    Verb {
        name,
        kind,
        payload: serde_json::to_value(payload).unwrap(),
    }
}

fn target() -> ProviderKey {
    message_key("INBOX", 7, 1)
}

fn mailbox(id: &str) -> MailboxId {
    MailboxId::try_from(id).unwrap()
}

fn draft_put(replacing: Option<ProviderKey>) -> DraftPut {
    DraftPut {
        draft: Draft::new(
            MessageIdHeader::new("imap-draft-0001@test.local").unwrap(),
            EmailAddress::new("alice@test.local"),
            vec![EmailAddress::new("bob@test.local")],
            "Subject",
            "Body",
        ),
        replacing,
        metadata: MessageMetadata::default(),
    }
}

fn unflagged_and_answered() -> MailEdit {
    MailEdit::SetKeywords {
        target: target(),
        add: std::iter::once(Keyword::system(SystemKeyword::Answered)).collect(),
        remove: std::iter::once(Keyword::system(SystemKeyword::Flagged)).collect(),
    }
}

fn to_trash() -> Verb {
    let trash = MailboxChange::Trash {
        target: mailbox("Projects"),
        seen: MailboxPlace {
            name: "Projects".to_owned(),
            parent: None,
        },
        trash: mailbox("Trash"),
    };
    verb("folder to trash", PendingOpKind::MailboxEdit, &trash)
}

fn verbs() -> Vec<Verb> {
    use PendingOpKind::{
        MailDraftDelete, MailDraftPut, MailEdit as Edit, MailLabelEdit, MailReport, MailboxEdit,
    };
    let report = MessageReport::new(target(), ReportVerdict::Junk, mailbox("Trash"));
    let create = MailboxChange::Create {
        name: "New".to_owned(),
        parent: None,
    };
    let rename = MailboxChange::Update {
        target: mailbox("Projects"),
        seen: MailboxPlace {
            name: "Projects".to_owned(),
            parent: None,
        },
        name: "New".to_owned(),
        parent: None,
    };
    let remove = MailboxChange::Delete {
        target: mailbox("Projects"),
    };
    let drop = LabelChange::Delete {
        target: LabelId::Keyword(Keyword::new("work").unwrap()),
    };
    let to_folder = MailEdit::move_to(target(), mailbox("Projects"));
    vec![
        verb("flag", Edit, &MailEdit::set_flagged(target(), true)),
        verb("two keywords", Edit, &unflagged_and_answered()),
        verb("move", Edit, &to_folder),
        verb("delete", Edit, &MailEdit::delete(target())),
        verb("report", MailReport, &report),
        verb("first draft save", MailDraftPut, &draft_put(None)),
        verb("draft save", MailDraftPut, &draft_put(Some(target()))),
        verb("draft removal", MailDraftDelete, &target()),
        verb("folder create", MailboxEdit, &create),
        verb("folder rename", MailboxEdit, &rename),
        to_trash(),
        verb("folder delete", MailboxEdit, &remove),
        verb("label delete", MailLabelEdit, &drop),
    ]
}

/// What the server does with one command, once it has carried it out.
#[derive(Debug, Clone, Copy)]
enum Fault {
    /// Writes this, with `TAG` as the command's tag, and closes the connection.
    Closes(&'static str),
    /// Never answers, and keeps the connection open.
    Silent,
    /// Answers with this completion.
    Says(&'static str),
}

/// Which command goes wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum At {
    /// The changing command of this number.
    Write(usize),
    /// Every other command that comes after this many changing ones and before the next.
    ReadAfter(usize),
}

/// What an account holds, and what its server can do.
#[derive(Debug, Clone, Copy)]
struct Site {
    capabilities: &'static str,
    folders: &'static str,
    /// The messages in every folder that carry the label.
    labelled: &'static str,
}

const SITE: Site = Site {
    capabilities: "IMAP4rev1 MOVE UIDPLUS SPECIAL-USE",
    folders: FOLDERS,
    labelled: "1",
};

/// What the server holds and how many changing commands it took.
struct Held {
    outbox: Arc<SqliteStore<ManualClock>>,
    clock: ManualClock,
    /// Whether a change reached the server that a process ending then would have made again.
    unrecorded: bool,
    writes: usize,
    by: &'static str,
    at: At,
    fault: Fault,
    site: Site,
    /// The folders the label was taken off in since another client last put it back.
    stripped: BTreeSet<String>,
}

const FOLDERS: &str = "* LIST () \"/\" INBOX\r\n* LIST () \"/\" Projects\r\n\
     * LIST (\\Drafts) \"/\" Drafts\r\n* LIST (\\Trash) \"/\" Trash\r\n";

/// Whether `command` changes mail or folders.
fn changes(command: &str) -> bool {
    [
        "UID STORE",
        "UID MOVE",
        "UID EXPUNGE",
        "CREATE",
        "RENAME",
        "DELETE",
        "APPEND",
    ]
    .iter()
    .any(|verb| command.starts_with(verb))
}

async fn serve(stream: DuplexStream, held: Arc<Mutex<Held>>) -> std::io::Result<()> {
    let mut stream = BufReader::new(stream);
    stream.write_all(b"* OK ready\r\n").await?;
    let mut open = String::new();
    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).await? == 0 {
            return Ok(());
        }
        let (tag, command) = line.trim_end().split_once(' ').unwrap_or(("*", ""));
        if let Some(size) = command.strip_prefix("APPEND").and_then(literal) {
            stream.write_all(b"+ go on\r\n").await?;
            stream.read_exact(&mut vec![0; size + 2]).await?;
        }
        let repeated = changes(command) && {
            let (outbox, clock) = {
                let held = held.lock().unwrap();
                (Arc::clone(&held.outbox), held.clock.clone())
            };
            would_be_repeated(&outbox, &clock).await
        };
        let answer = {
            let mut held = held.lock().unwrap();
            held.unrecorded |= repeated;
            let at = if changes(command) {
                held.writes += 1;
                held.by = "us";
                At::Write(held.writes)
            } else {
                At::ReadAfter(held.writes)
            };
            (at == held.at).then_some(held.fault)
        };
        if let Some(folder) = command.strip_prefix("SELECT ") {
            folder.clone_into(&mut open);
        } else if command.starts_with("UID STORE") {
            held.lock().unwrap().stripped.insert(open.clone());
        }
        match answer {
            Some(Fault::Closes(said)) => {
                return stream.write_all(said.replace("TAG", tag).as_bytes()).await;
            }
            Some(Fault::Silent) => return std::future::pending().await,
            Some(Fault::Says(said)) => {
                let said = format!("{tag} {said}\r\n");
                stream.write_all(said.as_bytes()).await?;
            }
            None => {
                let said = read(command, &open, &held.lock().unwrap());
                let said = format!("{said}{tag} OK done\r\n");
                stream.write_all(said.as_bytes()).await?;
            }
        }
    }
}

/// The size of the literal `command` ends with.
fn literal(command: &str) -> Option<usize> {
    let (_, size) = command.rsplit_once('{')?;
    size.strip_suffix('}')?.parse().ok()
}

/// The untagged lines `command` is answered with while the folder `open` is selected.
fn read(command: &str, open: &str, held: &Held) -> String {
    if command.starts_with("SELECT") || command.starts_with("EXAMINE") {
        "* 1 EXISTS\r\n* OK [PERMANENTFLAGS (\\*)] all\r\n* OK [UIDVALIDITY 7] v\r\n\
         * OK [UIDNEXT 2] n\r\n"
            .to_owned()
    } else if command == "CAPABILITY" {
        format!("* CAPABILITY {}\r\n", held.site.capabilities)
    } else if command == "ENABLE IMAP4rev2" {
        "* ENABLED IMAP4rev2\r\n".to_owned()
    } else if command.starts_with("LIST") {
        held.site.folders.to_owned()
    } else if command.starts_with("UID SEARCH KEYWORD") {
        let left = if held.stripped.contains(open) {
            ""
        } else {
            held.site.labelled
        };
        format!("* SEARCH {left}\r\n")
    } else if command.starts_with("UID SEARCH") {
        "* SEARCH 1\r\n".to_owned()
    } else {
        String::new()
    }
}

/// An account whose every connection is served by `held`.
fn provider(held: &Arc<Mutex<Held>>) -> ImapProvider<DuplexStream> {
    let server = Arc::clone(held);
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

/// What became of the write once later drains had their chance to repeat it.
#[derive(Debug, PartialEq, Eq)]
struct Became {
    outcome: &'static str,
    writes: usize,
    last_changed_by: &'static str,
    state: Option<PendingOpState>,
}

/// Whether the next process would make the write in the outbox again, had this one ended now.
async fn would_be_repeated(store: &SqliteStore<ManualClock>, clock: &ManualClock) -> bool {
    clock.advance(TTL + Duration::from_secs(1));
    let left = store.pending_op_state(PendingOpId::new(1)).await.unwrap();
    left == Some(PendingOpState::Pending)
}

/// Runs `verb` against the server of `site`, which makes every change and treats the command `at`
/// as `fault` says.
async fn became_at(site: Site, verb: &Verb, at: At, fault: Fault) -> Became {
    let clock = ManualClock::new("2026-01-02T03:04:05Z".parse().unwrap());
    let store = Arc::new(SqliteStore::open_in_memory(clock.clone()).unwrap());
    let held = Arc::new(Mutex::new(Held {
        outbox: Arc::clone(&store),
        clock: clock.clone(),
        unrecorded: false,
        writes: 0,
        by: "another client",
        at,
        fault,
        site,
        stripped: BTreeSet::new(),
    }));
    let provider = provider(&held);
    let account = AccountId::try_from("acct").unwrap();
    let op = store
        .enqueue_pending_op(
            account.clone(),
            PendingOp::new(
                IdempotencyKey::new("queued").unwrap(),
                verb.kind,
                ResourceKey::new("resource").unwrap(),
                verb.payload.clone(),
            ),
        )
        .await
        .unwrap();
    let drain = async || {
        drain_outbox(&provider, &*store, &account, WorkerId::new("w"), TTL)
            .await
            .unwrap()
    };
    let report = drain().await;
    assert_eq!(report.attempted.len(), 1, "{}: {report:?}", verb.name);
    let outcome = match &report.attempted[0].outcome {
        DrainOutcome::Succeeded => "made",
        DrainOutcome::AwaitingConfirmation { .. } => "unknown",
        DrainOutcome::Parked { .. } => "refused for now",
        DrainOutcome::Failed { .. } => "refused",
        other => panic!("{}: {other:?}", verb.name),
    };
    let unrecorded = held.lock().unwrap().unrecorded;
    assert!(!unrecorded, "{}: left without a record", verb.name);
    held.lock().unwrap().by = "another client";
    held.lock().unwrap().stripped.clear();
    for _ in 0..2 {
        clock.advance(Duration::from_hours(48));
        drain().await;
    }
    let state = store.pending_op_state(op).await.unwrap();
    let held = held.lock().unwrap();
    Became {
        outcome,
        writes: held.writes,
        last_changed_by: held.by,
        state,
    }
}

/// Unknown after `writes` changing commands, and never repeated.
fn unknown_after(kind: PendingOpKind, writes: usize) -> Became {
    Became {
        outcome: "unknown",
        writes,
        last_changed_by: "another client",
        state: Some(if kind == PendingOpKind::MailDraftPut {
            PendingOpState::NeedsConfirmation
        } else {
            PendingOpState::Cancelled
        }),
    }
}

/// Runs every verb with its first change treated as `fault` says, then fails once with all that
/// are not as `right` says.
async fn check(fault: Fault, right: impl Fn(&Verb, &Became) -> bool) {
    let mut wrong = Vec::new();
    for verb in verbs() {
        let got = became_at(SITE, &verb, At::Write(1), fault).await;
        if !right(&verb, &got) {
            wrong.push(format!("{}: {got:?}", verb.name));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

fn unknown(verb: &Verb, got: &Became) -> bool {
    *got == unknown_after(verb.kind, 1)
}

#[tokio::test]
async fn an_answer_that_never_came_leaves_the_write_unknown() {
    check(Fault::Closes(""), unknown).await;
}

#[tokio::test]
async fn an_answer_cut_short_leaves_the_write_unknown() {
    check(Fault::Closes("TAG O"), unknown).await;
}

#[tokio::test]
async fn a_server_that_says_goodbye_instead_leaves_the_write_unknown() {
    check(Fault::Closes("* BYE shutting down\r\n"), unknown).await;
}

#[tokio::test]
async fn an_answer_that_is_none_leaves_the_write_unknown() {
    check(Fault::Says("PERHAPS"), unknown).await;
}

#[tokio::test(start_paused = true)]
async fn a_server_that_goes_quiet_leaves_the_write_unknown() {
    check(Fault::Silent, unknown).await;
}

/// `NO [UNAVAILABLE]` changed nothing: the write goes out again when it is due.
#[tokio::test]
async fn a_refusal_for_now_is_tried_again() {
    check(Fault::Says("NO [UNAVAILABLE] later"), |_, got| {
        got.outcome == "refused for now"
            && got.writes > 1
            && got.state == Some(PendingOpState::Succeeded)
    })
    .await;
}

#[tokio::test]
async fn a_refusal_is_final() {
    check(Fault::Says("NO [LIMIT] never"), |_, got| {
        got.outcome == "refused" && got.writes == 1 && got.state == Some(PendingOpState::Failed)
    })
    .await;
}

#[path = "several_steps_tests.rs"]
mod several_steps;
