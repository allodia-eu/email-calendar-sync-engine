//! What a mail write becomes when the server made it and its answer was lost, cut short, or is no
//! answer to it at all: through the real transport and the outbox's drain, counting the writes
//! that reached the server, with another client changing the same thing before the next drain.

use core::time::Duration;
use std::sync::{Arc, Mutex};

use engine_core::{
    ids::{AccountId, MailboxId, MessageIdHeader, ProviderKey},
    mail::{EmailAddress, LabelId, MessageMetadata},
    write::{IdempotencyKey, PendingOp, PendingOpId, PendingOpKind, ResourceKey},
};
use engine_http::test_server::{answering, reply};
use engine_provider::{Draft, LabelChange, MailEdit, MessageReport, ReportVerdict};
use engine_store::{ManualClock, PendingOpState, Store, StoreRead, WorkerId};
use engine_sync::{DraftPut, DrainOutcome, MailboxChange, MailboxPlace, drain_outbox};
use serde_json::{Value, json};
use store_sqlite::SqliteStore;

use crate::{
    GmailProvider, GoogleClient,
    test_support::{retry, tls, user_agent},
};

const TTL: Duration = Duration::from_mins(5);

/// One verb of the mail surface: the op a host queues, and whether its success is read from the
/// status alone or from the object the answer names.
struct Verb {
    name: &'static str,
    kind: PendingOpKind,
    payload: Value,
    needs_the_answer: bool,
}

fn verb(name: &'static str, kind: PendingOpKind, payload: &impl serde::Serialize) -> Verb {
    Verb {
        name,
        kind,
        payload: serde_json::to_value(payload).unwrap(),
        needs_the_answer: matches!(
            name,
            "first draft save" | "draft save" | "folder create" | "label create"
        ),
    }
}

fn target() -> ProviderKey {
    ProviderKey::new("m1").unwrap()
}

fn mailbox(id: &str) -> MailboxId {
    MailboxId::try_from(id).unwrap()
}

fn draft_put(replacing: Option<ProviderKey>) -> DraftPut {
    DraftPut {
        draft: Draft::new(
            MessageIdHeader::new("google-draft-0001@test.local").unwrap(),
            EmailAddress::new("alice@test.local"),
            vec![EmailAddress::new("bob@test.local")],
            "Subject",
            "Body",
        ),
        replacing,
        metadata: MessageMetadata::default(),
    }
}

fn verbs() -> Vec<Verb> {
    use PendingOpKind::{
        MailDraftDelete, MailDraftPut, MailEdit as Edit, MailLabelEdit, MailReport, MailboxEdit,
    };
    let label = || LabelId::Mailbox(mailbox("L1"));
    let filed = MailEdit::SetMailboxes {
        target: target(),
        add: std::iter::once(mailbox("L1")).collect(),
        remove: std::collections::BTreeSet::new(),
    };
    let report = MessageReport::new(target(), ReportVerdict::Junk, mailbox("SPAM"));
    let create = MailboxChange::Create {
        name: "New".to_owned(),
        parent: None,
    };
    let seen = MailboxPlace {
        name: "Projects".to_owned(),
        parent: None,
    };
    let rename = MailboxChange::Update {
        target: mailbox("L1"),
        seen: seen.clone(),
        name: "New".to_owned(),
        parent: None,
    };
    let trash = MailboxChange::Trash {
        target: mailbox("L1"),
        seen,
        trash: mailbox("TRASH"),
    };
    let remove = MailboxChange::Delete {
        target: mailbox("L1"),
    };
    let make = LabelChange::Create {
        name: "Work".to_owned(),
        colour: None,
    };
    let recolour = LabelChange::Recolour {
        target: label(),
        colour: None,
    };
    let rename_label = LabelChange::Rename {
        target: label(),
        name: "Work".to_owned(),
    };
    let drop = LabelChange::Delete { target: label() };
    let to_trash = MailEdit::move_to(target(), mailbox("TRASH"));
    vec![
        verb("flag", Edit, &MailEdit::set_flagged(target(), true)),
        verb("label a message", Edit, &filed),
        verb("move", Edit, &MailEdit::move_to(target(), mailbox("L1"))),
        verb("move to trash", Edit, &to_trash),
        verb("delete", Edit, &MailEdit::delete(target())),
        verb("report", MailReport, &report),
        verb("first draft save", MailDraftPut, &draft_put(None)),
        verb("draft save", MailDraftPut, &draft_put(Some(target()))),
        verb("draft removal", MailDraftDelete, &target()),
        verb("folder create", MailboxEdit, &create),
        verb("folder rename", MailboxEdit, &rename),
        verb("folder to trash", MailboxEdit, &trash),
        verb("folder delete", MailboxEdit, &remove),
        verb("label create", MailLabelEdit, &make),
        verb("label recolour", MailLabelEdit, &recolour),
        verb("label rename", MailLabelEdit, &rename_label),
        verb("label delete", MailLabelEdit, &drop),
    ]
}

/// What the server holds and how many writes it took.
#[derive(Default)]
struct Held {
    /// Whether a change reached the server that a process ending then would have made again.
    unrecorded: bool,
    writes: usize,
    by: &'static str,
}

/// What became of the write once later drains had their chance to repeat it.
#[derive(Debug, PartialEq, Eq)]
struct Became {
    outcome: &'static str,
    writes: usize,
    last_changed_by: &'static str,
    state: Option<PendingOpState>,
}

fn json_reply(status: &str, body: &impl ToString) -> String {
    reply(status, "application/json", &body.to_string())
}

/// What the mailbox answers a read of `path` with.
fn read(path: &str) -> String {
    let label = |id: &str, name: &str, kind: &str| json!({ "id": id, "name": name, "type": kind });
    let found = if path.starts_with("/gmail/v1/users/me/labels/") {
        json!({ "id": "L1", "name": "Projects", "messagesTotal": 1, "messagesUnread": 0 })
    } else if path.starts_with("/gmail/v1/users/me/labels") {
        json!({ "labels": [
            label("INBOX", "INBOX", "system"),
            label("SPAM", "SPAM", "system"),
            label("TRASH", "TRASH", "system"),
            label("L1", "Projects", "user"),
        ] })
    } else if path.starts_with("/gmail/v1/users/me/messages/m1") {
        json!({ "id": "m1", "labelIds": ["L1"] })
    } else if path.starts_with("/gmail/v1/users/me/messages") {
        json!({ "messages": [{ "id": "m1" }] })
    } else {
        json!({})
    };
    json_reply("200 OK", &found)
}

/// Whether the next process would make the write in the outbox again, had this one ended now.
async fn would_be_repeated(store: &SqliteStore<ManualClock>, clock: &ManualClock) -> bool {
    clock.advance(TTL + Duration::from_secs(1));
    let left = store.pending_op_state(PendingOpId::new(1)).await.unwrap();
    left == Some(PendingOpState::Pending)
}

/// Runs `verb` against a server that makes every write and answers the first with `fault`.
async fn became(verb: &Verb, fault: String) -> Became {
    let held = Arc::new(Mutex::new(Held::default()));
    let server = Arc::clone(&held);
    let clock = ManualClock::new("2026-01-02T03:04:05Z".parse().unwrap());
    let store = Arc::new(SqliteStore::open_in_memory(clock.clone()).unwrap());
    let (outbox, time) = (Arc::clone(&store), clock.clone());
    let runtime = tokio::runtime::Handle::current();
    let (base, _seen) = answering(move |request| {
        let mut line = request.split(' ');
        let (method, path) = (line.next().unwrap_or(""), line.next().unwrap_or(""));
        if method == "GET" {
            return read(path);
        }
        let repeated = runtime.block_on(would_be_repeated(&outbox, &time));
        let mut held = server.lock().unwrap();
        held.unrecorded |= repeated;
        held.writes += 1;
        held.by = "us";
        if held.writes == 1 {
            fault.clone()
        } else {
            json_reply("200 OK", &json!({ "id": "m1" }))
        }
    });
    let client = GoogleClient::with_base("token", base, tls(), &retry(), &user_agent()).unwrap();
    let provider = GmailProvider::new(client);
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

/// Unknown, and never repeated.
fn unknown(verb: &Verb, got: &Became) -> bool {
    let kind = verb.kind;
    *got == Became {
        outcome: "unknown",
        writes: 1,
        last_changed_by: "another client",
        state: Some(if kind == PendingOpKind::MailDraftPut {
            PendingOpState::NeedsConfirmation
        } else {
            PendingOpState::Cancelled
        }),
    }
}

/// Runs every verb with its first write answered by `fault`, then fails once with all that are
/// not as `right` says.
async fn check(fault: &str, right: impl Fn(&Verb, &Became) -> bool) {
    let mut wrong = Vec::new();
    for verb in verbs() {
        let got = became(&verb, fault.to_owned()).await;
        if !right(&verb, &got) {
            wrong.push(format!("{}: {got:?}", verb.name));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Unknown where the adapter needs the object the answer names, and made where the status says it.
fn unknown_where_the_answer_is_needed(verb: &Verb, got: &Became) -> bool {
    if verb.needs_the_answer {
        unknown(verb, got)
    } else {
        got.outcome == "made" && got.last_changed_by == "another client"
    }
}

#[tokio::test]
async fn an_answer_that_never_came_leaves_the_write_unknown() {
    check("", unknown).await;
}

/// Whatever reason a server error names, it does not say that nothing was done.
#[tokio::test]
async fn a_server_error_leaves_the_write_unknown() {
    check(&json_reply("500 Internal Server Error", &""), unknown).await;
    for reason in ["backendError", "rateLimitExceeded"] {
        let body = json!({ "error": { "code": 503, "errors": [{ "reason": reason }] } });
        check(&json_reply("503 Service Unavailable", &body), unknown).await;
    }
}

#[tokio::test]
async fn a_gateway_timeout_leaves_the_write_unknown() {
    check(&json_reply("504 Gateway Timeout", &""), unknown).await;
}

#[tokio::test]
async fn an_answer_cut_short_leaves_unknown_what_only_it_would_say() {
    let cut = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 90\r\n\r\n{";
    check(cut, unknown_where_the_answer_is_needed).await;
}

#[tokio::test]
async fn an_empty_answer_leaves_unknown_what_only_it_would_say() {
    check(
        &json_reply("200 OK", &""),
        unknown_where_the_answer_is_needed,
    )
    .await;
    check(
        &json_reply("200 OK", &"{}"),
        unknown_where_the_answer_is_needed,
    )
    .await;
}

/// A throttle under `429` changed nothing: the write goes out again when it is due.
#[tokio::test]
async fn a_refusal_for_now_is_tried_again() {
    let busy = json_reply("429 Too Many Requests\r\nRetry-After: 3600", &"");
    check(&busy, |_, got| {
        got.outcome == "refused for now"
            && got.writes > 1
            && got.state == Some(PendingOpState::Succeeded)
    })
    .await;
}

/// A message that is not there is deleted.
#[tokio::test]
async fn deleting_a_message_that_is_gone_is_done() {
    let delete = verb(
        "delete",
        PendingOpKind::MailEdit,
        &MailEdit::delete(target()),
    );
    let gone = json_reply("404 Not Found", &json!({ "error": { "code": 404 } }));
    assert_eq!(became(&delete, gone).await.outcome, "made");
    let denied = json_reply("403 Forbidden", &json!({ "error": { "code": 403 } }));
    assert_eq!(became(&delete, denied).await.outcome, "refused");
}
