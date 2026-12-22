//! What a send becomes when the submitting request's answer is lost, cut short, or is not an answer
//! to the send at all: through the real transport and the outbox, counting the requests that
//! reached the server.
//!
//! Each case answers the first send as scripted and any later one as delivered, so a second
//! request shows as a second message.

use core::time::Duration;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use engine_core::{
    ids::{AccountId, MessageIdHeader},
    mail::EmailAddress,
};
use engine_http::test_server::{reply, scripted};
use engine_provider::Draft;
use engine_store::{ManualClock, PendingOpState, StoreRead, WorkerId};
use engine_sync::{SyncError, drain_outbox, submit_mail};
use serde_json::{Value, json};
use store_sqlite::SqliteStore;

use crate::{
    Credentials, JmapClient, JmapConfig, JmapProvider,
    error::JmapError,
    executor::Executor,
    provider::provider_test_support::{FakeExecutor, fixture},
    request::Request,
    response::Response,
    session::Session,
};

const SESSION: &str = r#"{"capabilities":{"urn:ietf:params:jmap:core":{},"urn:ietf:params:jmap:mail":{},"urn:ietf:params:jmap:submission":{}},"primaryAccounts":{"urn:ietf:params:jmap:mail":"c","urn:ietf:params:jmap:submission":"c"},"apiUrl":"https://mail.test.local/jmap/"}"#;

const DELIVERED_ANSWER: &str = r#"{"methodResponses":[["Email/set",{"created":{"draft":{"id":"e9"}}},"0"],["EmailSubmission/set",{"created":{"sub":{"id":"sub1"}}},"1"]]}"#;

/// The request that submits goes to the live client; the context read before each is canned, and
/// so is the removal of a draft whose submission was refused.
struct Submitting {
    canned: FakeExecutor,
    live: JmapClient,
    removed: Arc<Mutex<Vec<Value>>>,
}

#[async_trait]
impl Executor for Submitting {
    async fn execute(&self, request: &Request) -> Result<Response, JmapError> {
        let sent = request.to_json();
        if let Some(destroy) = sent["methodCalls"][0][1].get("destroy") {
            self.removed.lock().unwrap().push(destroy.clone());
            let gone = json!({ "methodResponses": [["Email/set", { "destroyed": destroy }, "0"]] });
            return Response::parse(&gone);
        }
        self.canned.execute(request).await
    }

    async fn submit(
        &self,
        request: &Request,
        hand_over: &engine_provider::HandOver<'_>,
    ) -> Result<Response, JmapError> {
        Executor::submit(&self.live, request, hand_over).await
    }

    async fn download(&self, _: &str) -> Result<Vec<u8>, JmapError> {
        unreachable!("a send without attachments downloads nothing")
    }

    async fn upload(
        &self,
        _: &str,
        _: &str,
        _: &[u8],
    ) -> Result<engine_core::ids::BlobId, JmapError> {
        unreachable!("a send without attachments uploads nothing")
    }

    fn session(&self) -> &Session {
        self.canned.session()
    }
}

const TTL: Duration = Duration::from_mins(5);

/// What became of a send, once a later drain had its chance to repeat it.
#[derive(Debug, PartialEq, Eq)]
struct Became {
    /// The host is told the message may have been sent; `None` where it is told it was.
    unknown: Option<bool>,
    /// The requests the server read.
    requests: usize,
    /// The send's row in the outbox; `None` where none is left waiting.
    state: Option<PendingOpState>,
}

/// It may have been sent: asked about, never repeated.
const UNKNOWN: Became = Became {
    unknown: Some(true),
    requests: 1,
    state: Some(PendingOpState::NeedsConfirmation),
};

/// It was refused for now: sent again when due, and delivered then.
const REFUSED: Became = Became {
    unknown: Some(false),
    requests: 2,
    state: None,
};

/// It was refused for good: kept as failed, for the person to act on.
const FAILED: Became = Became {
    unknown: Some(false),
    requests: 1,
    state: Some(PendingOpState::Failed),
};

/// A success whose body stops short of its stated length.
fn cut_short(status: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: 90\r\n\r\n{{\"id\""
    )
}

fn draft() -> Draft {
    Draft::new(
        MessageIdHeader::new("jmap-outcome-0001@test.local").unwrap(),
        EmailAddress::new("alice@test.local"),
        vec![EmailAddress::new("bob@test.local")],
        "Subject",
        "Body",
    )
}

async fn became(answer: String) -> Became {
    let drafted = answer.contains(DRAFTED);
    let (base, seen) = scripted(vec![
        json_reply("200 OK", SESSION),
        answer,
        json_reply("200 OK", DELIVERED_ANSWER),
    ]);
    let config = JmapConfig::new(
        base,
        Credentials::basic("alice", "pw"),
        engine_http::test_server::user_agent(),
    )
    .with_session_path("/jmap/session");
    let context = || fixture("submit_context_response.json");
    let removed = Arc::new(Mutex::new(Vec::new()));
    let provider = JmapProvider::with_executor(Box::new(Submitting {
        canned: FakeExecutor::new(vec![context(), context()]),
        live: JmapClient::connect(config).await.expect("session"),
        removed: Arc::clone(&removed),
    }));
    let clock = ManualClock::new("2026-01-02T03:04:05Z".parse().unwrap());
    let store = SqliteStore::open_in_memory(clock.clone()).unwrap();
    let account = AccountId::try_from("acct").unwrap();
    let draft = draft();
    let sent = submit_mail(&provider, &store, &account, WorkerId::new("w"), TTL, &draft).await;
    let unknown = match sent {
        Ok(_) => None,
        Err(SyncError::Provider(err)) => Some(err.requires_confirmation()),
        Err(other) => panic!("not the provider's answer: {other}"),
    };
    // Past any backoff, so whatever may be repeated is.
    clock.advance(Duration::from_hours(48));
    drain_outbox(&provider, &store, &account, WorkerId::new("w"), TTL)
        .await
        .unwrap();
    let rows = store.list_pending_ops(account).await.unwrap();
    // Without the session's own.
    let requests = seen.lock().unwrap().len() - 1;
    let left = drafted && removed.lock().unwrap().is_empty() && unknown == Some(false);
    assert!(!left, "a refused submission left its draft behind");
    assert!(
        removed
            .lock()
            .unwrap()
            .iter()
            .all(|ids| *ids == json!(["e9"]))
    );
    assert!(unknown == Some(false) || removed.lock().unwrap().is_empty());
    Became {
        unknown,
        requests,
        state: rows
            .first()
            .map(|row| row.state)
            .filter(|state| *state != PendingOpState::Succeeded),
    }
}

/// Runs every case, then fails once with all that differ.
async fn check(cases: Vec<(&str, String, Became)>) {
    let mut wrong = Vec::new();
    for (name, answer, expected) in cases {
        let got = became(answer).await;
        if got != expected {
            wrong.push(format!("{name}: {got:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

fn json_reply(status: &str, body: &str) -> String {
    reply(status, "application/json", body)
}

/// The answers to the two calls that make a send.
fn answers(email: &str, submission: &str) -> String {
    json_reply(
        "200 OK",
        &format!(r#"{{"methodResponses":[{email}{submission}]}}"#),
    )
}

const DRAFTED: &str = r#"["Email/set",{"created":{"draft":{"id":"e9"}}},"0"]"#;

/// The server can have sent the message and then failed to say so. A server error is no
/// statement that it did not, and nor is a timeout something in front of it gave, a redirect, or
/// an answer nobody can read.
#[tokio::test]
async fn an_answer_that_does_not_refuse_the_send_leaves_it_unknown() {
    let untyped = r#"{"type":"about:blank","status":500,"title":"Internal Server Error"}"#;
    let own = r#"{"type":"https://mail.test.local/problems/busy","status":503}"#;
    check(vec![
        ("dropped", String::new(), UNKNOWN),
        ("cut short", cut_short("200 OK"), UNKNOWN),
        ("empty", json_reply("200 OK", ""), UNKNOWN),
        ("not json", json_reply("200 OK", "<html>"), UNKNOWN),
        (
            "500 empty",
            json_reply("500 Internal Server Error", ""),
            UNKNOWN,
        ),
        (
            "500",
            json_reply("500 Internal Server Error", untyped),
            UNKNOWN,
        ),
        (
            "500 cut short",
            cut_short("500 Internal Server Error"),
            UNKNOWN,
        ),
        ("502", json_reply("502 Bad Gateway", ""), UNKNOWN),
        (
            "503 empty",
            json_reply("503 Service Unavailable", ""),
            UNKNOWN,
        ),
        ("503", json_reply("503 Service Unavailable", own), UNKNOWN),
        ("504", json_reply("504 Gateway Timeout", ""), UNKNOWN),
        ("408", json_reply("408 Request Timeout", ""), UNKNOWN),
        (
            "303",
            json_reply("303 See Other\r\nLocation: /elsewhere", ""),
            UNKNOWN,
        ),
    ])
    .await;
}

/// The draft was answered and its submission was not, or not in full.
#[tokio::test]
async fn an_answer_that_leaves_the_submission_open_leaves_the_send_unknown() {
    let partial = r#",["error",{"type":"serverPartialFail"},"1"]"#;
    let nowhere = r#",["EmailSubmission/set",{"created":{}},"1"]"#;
    let no_id = r#",["EmailSubmission/set",{"created":{"sub":{}}},"1"]"#;
    let sent = r#"["EmailSubmission/set",{"created":{"sub":{"id":"sub1"}}},"1"]"#;
    check(vec![
        ("nothing answered", answers("", ""), UNKNOWN),
        ("no submission", answers(DRAFTED, ""), UNKNOWN),
        ("partly made", answers(DRAFTED, partial), UNKNOWN),
        ("named nowhere", answers(DRAFTED, nowhere), UNKNOWN),
        ("no submission id", answers(DRAFTED, no_id), UNKNOWN),
        ("submitted, no draft answer", answers("", sent), UNKNOWN),
    ])
    .await;
}

/// A refusal the answer states is one, whatever status carries it: a request-level problem
/// (RFC 8620 §3.6.1) ran nothing, a method error other than `serverPartialFail` changed
/// nothing (§3.6.2), and a `SetError` refused the object.
#[tokio::test]
async fn a_refusal_the_answer_states_is_one() {
    let limit = r#"{"type":"urn:ietf:params:jmap:error:limit","limit":"maxConcurrentRequests"}"#;
    let failed = r#",["error",{"type":"serverFail"},"1"]"#;
    let forbidden =
        r#",["EmailSubmission/set",{"notCreated":{"sub":{"type":"forbiddenFrom"}}},"1"]"#;
    let undrafted = r#"["Email/set",{"notCreated":{"draft":{"type":"overQuota"}}},"0"]"#;
    let unavailable = r#"["error",{"type":"serverUnavailable"},"0"]"#;
    let unresolved =
        r#",["EmailSubmission/set",{"notCreated":{"sub":{"type":"invalidProperties"}}},"1"]"#;
    check(vec![
        (
            "503 limit",
            json_reply("503 Service Unavailable", limit),
            REFUSED,
        ),
        ("400 cut short", cut_short("400 Bad Request"), REFUSED),
        ("serverFail", answers(DRAFTED, failed), REFUSED),
        ("forbiddenFrom", answers(DRAFTED, forbidden), FAILED),
        ("no draft made", answers(undrafted, unresolved), REFUSED),
        (
            "no draft made, no submission",
            answers(unavailable, ""),
            REFUSED,
        ),
    ])
    .await;
}

/// The context read before the submission sends nothing, so a server error to it is retried as
/// any read is.
#[tokio::test]
async fn a_server_error_before_the_submission_is_not_an_unknown_send() {
    let (base, seen) = scripted(vec![
        json_reply("200 OK", SESSION),
        json_reply("500 Internal Server Error", ""),
    ]);
    let config = JmapConfig::new(
        base,
        Credentials::basic("alice", "pw"),
        engine_http::test_server::user_agent(),
    )
    .with_session_path("/jmap/session");
    let client = JmapClient::connect(config).await.expect("session");
    let err = crate::submit::send(
        &client,
        "c",
        "c",
        &draft(),
        &engine_provider::HandOver::new(&engine_provider::Unrecorded),
    )
    .await
    .unwrap_err();
    assert!(err.is_retryable() && !err.requires_confirmation(), "{err}");
    assert_eq!(seen.lock().unwrap().len(), 2, "the session and the read");
}
