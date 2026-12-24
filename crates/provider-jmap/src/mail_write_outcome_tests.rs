//! What a mail write becomes when the server made it and its answer was lost, cut short, or is no
//! answer to it at all: through the real transport and the outbox's drain, counting the writes
//! that reached the server, with another client changing the same thing before the next drain.

use core::time::Duration;
use std::sync::{Arc, Mutex};

use engine_core::{
    ids::{AccountId, MailboxId, MessageIdHeader, ProviderKey},
    mail::{EmailAddress, Keyword, LabelId, MessageMetadata},
    write::{IdempotencyKey, PendingOp, PendingOpId, PendingOpKind, ResourceKey},
};
use engine_http::test_server::{answering, reply, user_agent};
use engine_provider::{Draft, LabelChange, MailEdit, MessageReport, ReportVerdict};
use engine_store::{ManualClock, PendingOpState, Store, StoreRead, WorkerId};
use engine_sync::{DraftPut, DrainOutcome, MailboxChange, MailboxPlace, drain_outbox};
use serde_json::{Value, json};
use store_sqlite::SqliteStore;

use crate::{Credentials, JmapClient, JmapConfig, JmapProvider};

const SESSION: &str = r#"{"capabilities":{"urn:ietf:params:jmap:core":{"maxObjectsInSet":1},"urn:ietf:params:jmap:mail":{}},"primaryAccounts":{"urn:ietf:params:jmap:mail":"c"},"apiUrl":"https://mail.test.local/jmap/"}"#;

const TTL: Duration = Duration::from_mins(5);

/// One verb of the mail surface: the op a host queues, and the server's answer to its `/set`.
struct Verb {
    name: &'static str,
    kind: PendingOpKind,
    payload: Value,
    method: &'static str,
    done: Value,
}

fn target() -> ProviderKey {
    ProviderKey::new("e1").unwrap()
}

fn mailbox(id: &str) -> MailboxId {
    MailboxId::try_from(id).unwrap()
}

fn draft() -> Draft {
    Draft::new(
        MessageIdHeader::new("jmap-draft-0001@test.local").unwrap(),
        EmailAddress::new("alice@test.local"),
        vec![EmailAddress::new("bob@test.local")],
        "Subject",
        "Body",
    )
}

fn verb(
    name: &'static str,
    kind: PendingOpKind,
    payload: &impl serde::Serialize,
    method: &'static str,
    done: Value,
) -> Verb {
    Verb {
        name,
        kind,
        payload: serde_json::to_value(payload).unwrap(),
        method,
        done,
    }
}

fn verbs() -> Vec<Verb> {
    use PendingOpKind::{
        MailDraftDelete, MailDraftPut, MailEdit as Edit, MailLabelEdit, MailReport, MailboxEdit,
    };
    let updated = || json!({ "updated": { "e1": null } });
    let put = |replacing: Option<ProviderKey>| DraftPut {
        draft: draft(),
        replacing,
        metadata: MessageMetadata::default(),
    };
    let label = LabelId::Keyword(Keyword::new("work").unwrap());
    let report = MessageReport::new(target(), ReportVerdict::Junk, mailbox("junk"));
    vec![
        verb(
            "flag",
            Edit,
            &MailEdit::set_flagged(target(), true),
            "Email/set",
            updated(),
        ),
        verb(
            "move",
            Edit,
            &MailEdit::move_to(target(), mailbox("f1")),
            "Email/set",
            updated(),
        ),
        verb(
            "delete",
            Edit,
            &MailEdit::delete(target()),
            "Email/set",
            json!({ "destroyed": ["e1"] }),
        ),
        verb("report", MailReport, &report, "Email/set", updated()),
        verb(
            "first draft save",
            MailDraftPut,
            &put(None),
            "Email/set",
            json!({ "created": { "draft": { "id": "e2" } } }),
        ),
        verb(
            "draft save",
            MailDraftPut,
            &put(Some(target())),
            "Email/set",
            json!({ "created": { "draft": { "id": "e2" } }, "destroyed": ["e1"] }),
        ),
        verb(
            "draft removal",
            MailDraftDelete,
            &target(),
            "Email/set",
            json!({ "destroyed": ["e1"] }),
        ),
        verb(
            "folder create",
            MailboxEdit,
            &MailboxChange::Create {
                name: "New".to_owned(),
                parent: None,
            },
            "Mailbox/set",
            json!({ "created": { "new": { "id": "f2" } } }),
        ),
        verb(
            "folder rename",
            MailboxEdit,
            &MailboxChange::Update {
                target: mailbox("f1"),
                seen: MailboxPlace {
                    name: "Projects".to_owned(),
                    parent: None,
                },
                name: "New".to_owned(),
                parent: None,
            },
            "Mailbox/set",
            json!({ "updated": { "f1": null } }),
        ),
        verb(
            "folder delete",
            MailboxEdit,
            &MailboxChange::Delete {
                target: mailbox("f1"),
            },
            "Mailbox/set",
            json!({ "destroyed": ["f3", "f1"] }),
        ),
        verb(
            "label delete",
            MailLabelEdit,
            &LabelChange::Delete { target: label },
            "Email/set",
            updated(),
        ),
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

fn answers(method: &str, result: &Value) -> String {
    json(
        "200 OK",
        &json!({ "methodResponses": [[method, result, "0"]] }),
    )
}

fn json(status: &str, body: &impl ToString) -> String {
    reply(status, "application/json", &body.to_string())
}

/// Whether the next process would make the write in the outbox again, had this one ended now.
async fn would_be_repeated(store: &SqliteStore<ManualClock>, clock: &ManualClock) -> bool {
    clock.advance(TTL + Duration::from_secs(1));
    let left = store.pending_op_state(PendingOpId::new(1)).await.unwrap();
    left == Some(PendingOpState::Pending)
}

/// Runs `verb` against a server that makes every write and answers the first with `first`.
async fn became(verb: &Verb, first: String) -> Became {
    became_in(&["e1"], verb, vec![first]).await
}

/// Runs `verb` against a server that holds the messages `ids`, makes every write and gives
/// `answers` in turn, then what it gives a write it made.
async fn became_in(
    ids: &'static [&'static str],
    verb: &Verb,
    answers_in_turn: Vec<String>,
) -> Became {
    let held = Arc::new(Mutex::new(Held::default()));
    let (server, method, done) = (Arc::clone(&held), verb.method, verb.done.clone());
    let clock = ManualClock::new("2026-01-02T03:04:05Z".parse().unwrap());
    let store = Arc::new(SqliteStore::open_in_memory(clock.clone()).unwrap());
    let (outbox, time) = (Arc::clone(&store), clock.clone());
    let runtime = tokio::runtime::Handle::current();
    let (base, _seen) = answering(move |request| {
        let body = request.split_once("\r\n\r\n").map_or("", |(_, body)| body);
        if body.contains("/set\"") {
            let repeated = runtime.block_on(would_be_repeated(&outbox, &time));
            let mut held = server.lock().unwrap();
            held.unrecorded |= repeated;
            held.writes += 1;
            held.by = "us";
            return (answers_in_turn.get(held.writes - 1).cloned())
                .unwrap_or_else(|| answers(method, &done));
        }
        if body.contains("Mailbox/get") && body.contains("Email/get") {
            // What a delete is decided on: the message is in Trash alone.
            let trash = json!([{ "id": "t", "name": "Trash", "role": "trash" }]);
            let filed = json!([{ "id": "e1", "mailboxIds": { "t": true } }]);
            return json(
                "200 OK",
                &json!({ "methodResponses": [
                    ["Mailbox/get", { "state": "s1", "list": trash }, "0"],
                    ["Email/get", { "state": "s1", "list": filed }, "1"],
                ] }),
            );
        }
        if body.contains("Mailbox/get") {
            let boxes = json!([
                { "id": "d", "name": "Drafts", "role": "drafts" },
                { "id": "junk", "name": "Junk", "role": "junk" },
                { "id": "t", "name": "Trash", "role": "trash" },
                { "id": "f1", "name": "Projects", "role": null },
                { "id": "f3", "name": "2026", "role": null, "parentId": "f1" },
            ]);
            let list = json!({ "state": "s1", "list": boxes });
            // A snapshot asks for the state and the ids first, in the same request.
            let ids =
                json!({ "ids": ["d", "junk", "t", "f1", "f3"], "queryState": "s1", "total": 5 });
            let state = json!({ "state": "s1", "list": [] });
            let walked = json!([
                ["Mailbox/get", state, "state"],
                ["Mailbox/query", ids, "0"],
                ["Mailbox/get", list, "1"]
            ]);
            return if body.contains("Mailbox/query") {
                json("200 OK", &json!({ "methodResponses": walked }))
            } else {
                answers("Mailbox/get", &list)
            };
        }
        if body.contains("Email/query") {
            let ids = if body.contains("\"position\":0") {
                json!(ids)
            } else {
                json!([])
            };
            return answers("Email/query", &json!({ "ids": ids }));
        }
        if body.contains("Email/get") {
            return answers("Email/get", &json!({ "state": "s1", "list": [] }));
        }
        json("200 OK", &SESSION)
    });
    let config = JmapConfig::new(base, Credentials::basic("alice", "pw"), user_agent())
        .with_session_path("/jmap/session");
    let client = JmapClient::connect(config).await.expect("session");
    let provider = JmapProvider::with_executor(Box::new(client));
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

fn unknown(kind: PendingOpKind) -> Became {
    unknown_after(kind, 1)
}

/// Unknown after `writes` requests, and never repeated.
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

/// Runs every verb against `first`, then fails once with all that differ from `expected`.
async fn check(first: impl Fn(&Verb) -> String, expected: impl Fn(&Verb) -> Became) {
    let mut wrong = Vec::new();
    for verb in verbs() {
        let got = became(&verb, first(&verb)).await;
        if got != expected(&verb) {
            wrong.push(format!("{}: {got:?}", verb.name));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[tokio::test]
async fn an_answer_that_never_came_leaves_the_write_unknown() {
    check(|_| String::new(), |verb| unknown(verb.kind)).await;
}

#[tokio::test]
async fn an_answer_cut_short_leaves_the_write_unknown() {
    let cut = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 90\r\n\r\n{";
    check(|_| cut.to_owned(), |verb| unknown(verb.kind)).await;
}

#[tokio::test]
async fn an_empty_answer_leaves_the_write_unknown() {
    check(|_| json("200 OK", &""), |verb| unknown(verb.kind)).await;
}

#[tokio::test]
async fn a_server_error_leaves_the_write_unknown() {
    check(
        |_| json("500 Internal Server Error", &""),
        |verb| unknown(verb.kind),
    )
    .await;
}

#[tokio::test]
async fn a_gateway_timeout_leaves_the_write_unknown() {
    check(
        |_| json("504 Gateway Timeout", &""),
        |verb| unknown(verb.kind),
    )
    .await;
}

/// RFC 8620 §5.3 has every object named as done or refused; one named nowhere may be either.
#[tokio::test]
async fn an_answer_that_names_the_object_nowhere_leaves_the_write_unknown() {
    let nowhere = json!({ "created": null, "updated": null, "destroyed": null });
    check(
        |verb| answers(verb.method, &nowhere),
        |verb| unknown(verb.kind),
    )
    .await;
}

/// The request-level problem and the method errors that RFC 8620 §3.6 says changed nothing: the
/// write goes out again when it is due.
#[tokio::test]
async fn a_refusal_for_now_is_tried_again() {
    let limit = r#"{"type":"urn:ietf:params:jmap:error:limit","limit":"maxConcurrentRequests"}"#;
    check(
        |_| json("503 Service Unavailable", &limit),
        |verb| Became {
            outcome: "refused for now",
            // A draft saved again takes a second request, for the copy it replaces.
            writes: if verb.name == "draft save" { 3 } else { 2 },
            last_changed_by: "us",
            state: Some(PendingOpState::Succeeded),
        },
    )
    .await;
}

#[path = "several_steps_tests.rs"]
mod several_steps;
