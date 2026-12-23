//! What an edit under a guard sends, and what its answer proves.

use std::sync::Arc;

use engine_core::{error::FailureClass, ids::ProviderKey, sync::SyncState};
use engine_provider::{
    Account, Checkpoint, FeedScope, MailEdit, MailEditReceipt, NotApplied, RAW_STATE_FEED,
    WriteEvidence,
};
use serde_json::{Value, json};

use super::{JmapAccount, evidence};
use crate::{
    error::JmapError,
    provider::provider_test_support::{FakeExecutor, account, recording},
};

fn over(responses: Vec<Value>) -> (JmapAccount, Arc<FakeExecutor>) {
    let (provider, exec) = recording(responses);
    (JmapAccount::new(provider, account()), exec)
}

fn key(id: &str) -> ProviderKey {
    ProviderKey::new(id).unwrap()
}

fn flag(id: &str) -> MailEdit {
    MailEdit::set_flagged(key(id), true)
}

fn guard(jmap: &JmapAccount, state: &str) -> Checkpoint {
    Checkpoint::new(jmap.scope(), SyncState::new(state))
}

/// An `Email/set` answer that updated `id` and left the account's mail in `state`.
fn updated(id: &str, state: &str) -> Value {
    json!({ "methodResponses": [
        ["Email/set", { "oldState": "s0", "newState": state, "updated": { id: null } }, "0"]
    ]})
}

fn method_error(error_type: &str) -> Value {
    json!({ "methodResponses": [["error", { "type": error_type }, "0"]] })
}

/// The mailboxes and `e1`, in Trash alone, read at `state`; gone when `there` is false.
fn place(state: &str, there: bool) -> Value {
    let list = if there {
        json!([{ "id": "e1", "mailboxIds": { "t": true } }])
    } else {
        json!([])
    };
    json!({ "methodResponses": [
        ["Mailbox/get", { "state": "m", "list": [{ "id": "t", "name": "Trash", "role": "trash" }] }, "0"],
        ["Email/get", { "state": state, "list": list }, "1"]
    ]})
}

/// The `ifInState` of each `Email/set` sent.
fn guards(exec: &FakeExecutor) -> Vec<Value> {
    let requests = exec.requests.lock().unwrap();
    let calls = requests
        .iter()
        .flat_map(|request| request["methodCalls"].as_array().unwrap());
    calls
        .filter(|call| call[0] == "Email/set")
        .map(|call| call[1]["ifInState"].clone())
        .collect()
}

async fn edit(
    jmap: &JmapAccount,
    edits: &[MailEdit],
    guard: Option<&Checkpoint>,
) -> WriteEvidence<MailEditReceipt> {
    jmap.mail_writes().unwrap().edit(edits, guard).await
}

fn why(evidence: &WriteEvidence<MailEditReceipt>) -> Result<&'static str, NotApplied> {
    match evidence {
        WriteEvidence::Applied(_) => Ok("applied"),
        WriteEvidence::Unknown(_) => Ok("unknown"),
        WriteEvidence::Unapplied(why, _) => Err(*why),
        WriteEvidence::Partial(_) => Ok("partial"),
    }
}

fn each(evidence: WriteEvidence<MailEditReceipt>) -> Vec<Result<&'static str, NotApplied>> {
    let WriteEvidence::Partial(items) = evidence else {
        panic!("several edits settle one by one: {evidence:?}");
    };
    items.iter().map(|(_, evidence)| why(evidence)).collect()
}

#[tokio::test]
async fn each_edit_is_guarded_by_the_state_the_one_before_it_left() {
    let (jmap, exec) = over(vec![updated("e1", "s2"), updated("e2", "s3")]);
    // A widening's place may ride in the checkpoint; the server knows only the state.
    let from = guard(&jmap, "band:e9\ns1");
    let evidence = edit(&jmap, &[flag("e1"), flag("e2")], Some(&from)).await;
    assert_eq!(each(evidence), [Ok("applied"), Ok("applied")]);
    assert_eq!(guards(&exec), [json!("s1"), json!("s2")]);
}

#[tokio::test]
async fn an_edit_without_a_guard_sends_none() {
    let (jmap, exec) = over(vec![updated("e1", "s2"), updated("e2", "s3")]);
    let evidence = edit(&jmap, &[flag("e1"), flag("e2")], None).await;
    assert_eq!(each(evidence), [Ok("applied"), Ok("applied")]);
    assert_eq!(guards(&exec), [Value::Null, Value::Null]);
}

#[tokio::test]
async fn an_edit_of_mail_that_moved_on_is_stale_and_so_is_every_one_after_it() {
    let (jmap, exec) = over(vec![
        method_error("stateMismatch"),
        method_error("stateMismatch"),
    ]);
    let from = guard(&jmap, "s1");
    let evidence = edit(&jmap, &[flag("e1"), flag("e2")], Some(&from)).await;
    assert_eq!(
        each(evidence),
        [Err(NotApplied::Stale), Err(NotApplied::Stale)]
    );
    assert_eq!(guards(&exec), [json!("s1"), json!("s1")]);
}

/// The edit may have moved the state, and no answer named the new one: the next edit keeps the
/// old guard, which refuses it if so.
#[tokio::test]
async fn an_edit_after_a_lost_answer_keeps_the_old_guard() {
    let lost = json!({ "methodResponses": [] });
    let (jmap, exec) = over(vec![lost, method_error("stateMismatch")]);
    let from = guard(&jmap, "s1");
    let evidence = edit(&jmap, &[flag("e1"), flag("e2")], Some(&from)).await;
    assert_eq!(each(evidence), [Ok("unknown"), Err(NotApplied::Stale)]);
    assert_eq!(guards(&exec), [json!("s1"), json!("s1")]);
}

#[tokio::test]
async fn a_delete_sends_the_callers_guard() {
    let destroyed = json!({ "methodResponses": [
        ["Email/set", { "newState": "s2", "destroyed": ["e1"] }, "0"]
    ]});
    let (jmap, exec) = over(vec![place("s1", true), destroyed, updated("e2", "s3")]);
    let from = guard(&jmap, "s1");
    let edits = [MailEdit::delete(key("e1")), flag("e2")];
    let evidence = edit(&jmap, &edits, Some(&from)).await;
    assert_eq!(each(evidence), [Ok("applied"), Ok("applied")]);
    assert_eq!(guards(&exec), [json!("s1"), json!("s2")]);
}

/// Without a guard a delete reads the message again when the account moved; with one it does not,
/// since what the caller decided on is gone. A message gone meanwhile is the same.
#[tokio::test]
async fn a_delete_is_stale_once_the_account_left_the_callers_guard() {
    for there in [true, false] {
        let (jmap, exec) = over(vec![place("s2", there)]);
        let from = guard(&jmap, "s1");
        let evidence = edit(&jmap, &[MailEdit::delete(key("e1"))], Some(&from)).await;
        assert_eq!(why(&evidence), Err(NotApplied::Stale), "{evidence:?}");
        assert_eq!(exec.request_count(), 1, "nothing is written");
    }
    // The account moves between the read and the write.
    let (jmap, exec) = over(vec![place("s1", true), method_error("stateMismatch")]);
    let from = guard(&jmap, "s1");
    let evidence = edit(&jmap, &[MailEdit::delete(key("e1"))], Some(&from)).await;
    assert_eq!(why(&evidence), Err(NotApplied::Stale));
    assert_eq!(exec.request_count(), 2, "and is not read again");
}

#[tokio::test]
async fn a_guard_of_another_scope_is_refused_before_anything_is_sent() {
    let (jmap, exec) = over(Vec::new());
    let other = FeedScope::new(jmap.scope().scope().clone(), RAW_STATE_FEED + 1);
    let from = Checkpoint::new(other, SyncState::new("s1"));
    let evidence = edit(&jmap, &[flag("e1")], Some(&from)).await;
    assert_eq!(why(&evidence), Err(NotApplied::Local));
    assert_eq!(exec.request_count(), 0);
}

#[tokio::test]
async fn a_throttle_ends_the_batch() {
    let (jmap, exec) = over(vec![method_error("rateLimit")]);
    let evidence = edit(&jmap, &[flag("e1"), flag("e2")], None).await;
    assert_eq!(
        each(evidence),
        [Err(NotApplied::Throttled), Err(NotApplied::NeverSent)]
    );
    assert_eq!(exec.request_count(), 1);
}

#[tokio::test]
async fn an_edit_jmap_has_no_words_for_is_unsupported() {
    let (jmap, exec) = over(Vec::new());
    let blue = engine_core::mail::Category::new("Blue").unwrap();
    let edits = [MailEdit::SetCategories {
        target: key("e1"),
        add: [blue].into_iter().collect(),
        remove: std::collections::BTreeSet::new(),
    }];
    let evidence = edit(&jmap, &edits, None).await;
    assert_eq!(why(&evidence), Err(NotApplied::Unsupported));
    assert_eq!(exec.request_count(), 0);
}

/// A failure that leaves the write's outcome open is unknown; the same failure of the read before
/// a delete is not, since no write was sent.
#[tokio::test]
async fn an_answer_that_says_nothing_is_unknown_for_a_write_and_not_for_the_read_before_it() {
    let lost = json!({ "methodResponses": [] });
    let (jmap, _) = over(vec![lost.clone()]);
    let evidence = edit(&jmap, &[flag("e1")], None).await;
    assert_eq!(why(&evidence), Ok("unknown"));
    assert!(evidence.forbids_replay());

    let (jmap, _) = over(vec![lost]);
    let evidence = edit(&jmap, &[MailEdit::delete(key("e1"))], None).await;
    assert_eq!(why(&evidence), Err(NotApplied::NeverSent));
}

#[test]
fn a_refusal_says_why_and_a_server_error_after_the_write_is_unknown() {
    let after_write = |error: JmapError| evidence(error.after_write());
    for status in [500, 502, 503, 504] {
        let evidence = after_write(JmapError::status(status, ""));
        assert_eq!(why(&evidence), Ok("unknown"), "HTTP {status}");
    }
    for (error, expected) in [
        (JmapError::status(403, ""), NotApplied::Refused),
        (JmapError::status(429, ""), NotApplied::Throttled),
        (JmapError::set("e1", "forbidden"), NotApplied::Refused),
        (JmapError::set("e1", "notFound"), NotApplied::Stale),
        (JmapError::NotInTrash("e1".to_owned()), NotApplied::Refused),
    ] {
        assert_eq!(why(&after_write(error)), Err(expected));
    }
}

/// One meaning, one class: whichever call the account's move refuses, the error is a conflict,
/// which is never sent again as it stands.
#[tokio::test]
async fn a_stale_edit_is_a_conflict_whatever_refused_it() {
    let moved = || method_error("stateMismatch");
    for (name, edits, replies) in [
        ("a flag", flag("e1"), vec![moved()]),
        (
            "a read",
            MailEdit::delete(key("e1")),
            vec![place("s2", true)],
        ),
        (
            "a delete",
            MailEdit::delete(key("e1")),
            vec![place("s1", true), moved()],
        ),
    ] {
        let (jmap, _) = over(replies);
        let from = guard(&jmap, "s1");
        match edit(&jmap, &[edits], Some(&from)).await {
            WriteEvidence::Unapplied(NotApplied::Stale, error) => {
                assert_eq!(error.class(), FailureClass::Conflict, "{name}: {error}");
            }
            other => panic!("{name}: {other:?}"),
        }
    }
}

/// The message is where the guard's own read had it, so reading again would change nothing.
#[tokio::test]
async fn a_delete_of_a_message_outside_trash_is_refused_and_not_stale() {
    let mut place = place("s1", true);
    place["methodResponses"][1][1]["list"][0]["mailboxIds"] = json!({ "in": true });
    let (jmap, exec) = over(vec![place]);
    let from = guard(&jmap, "s1");
    let evidence = edit(&jmap, &[MailEdit::delete(key("e1"))], Some(&from)).await;
    assert_eq!(why(&evidence), Err(NotApplied::Refused), "{evidence:?}");
    assert_eq!(exec.request_count(), 1);
}
