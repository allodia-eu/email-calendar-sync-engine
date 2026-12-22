//! What a send becomes when `sendMail`'s answer is lost, cut short, or is not an answer to the send
//! at all: through the real transport and the outbox, counting the requests that reached the
//! server.
//!
//! Each case answers the first send as scripted and any later one as delivered, so a second
//! request shows as a second message.

use core::time::Duration;

use engine_core::{
    ids::{AccountId, MessageIdHeader},
    mail::{EmailAddress, Keyword},
};
use engine_http::test_server::{reply, scripted};
use engine_provider::{Draft, KeywordName};
use engine_store::{Confirmation, ManualClock, PendingOpState, Store, StoreRead, WorkerId};
use engine_sync::{SyncError, drain_outbox, submit_mail};
use store_sqlite::SqliteStore;

use crate::{
    GraphClient, GraphProvider,
    test_support::{retry, tls, user_agent},
};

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

const DELIVERED: Became = Became {
    unknown: None,
    requests: 1,
    state: None,
};

/// A success whose body stops short of its stated length.
fn cut_short(status: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: 90\r\n\r\n{{\"id\""
    )
}

fn provider_at(base: String) -> GraphProvider {
    let client = GraphClient::with_base("token", base, tls(), &retry(), &user_agent()).unwrap();
    GraphProvider::new(client, "inbox".try_into().unwrap())
}

fn store_and_clock() -> (SqliteStore<ManualClock>, ManualClock) {
    let clock = ManualClock::new("2026-01-02T03:04:05Z".parse().unwrap());
    (SqliteStore::open_in_memory(clock.clone()).unwrap(), clock)
}

fn draft() -> Draft {
    Draft::new(
        MessageIdHeader::new("graph-outcome-0001@test.local").unwrap(),
        EmailAddress::new("alice@test.local"),
        vec![EmailAddress::new("bob@test.local")],
        "Subject",
        "Body",
    )
}

async fn became(answer: String) -> Became {
    let (base, seen) = scripted(vec![answer, reply("202 Accepted", "text/plain", "")]);
    let provider = provider_at(base);
    let (store, clock) = store_and_clock();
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
    let requests = seen.lock().unwrap().len();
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

fn json(status: &str, body: &str) -> String {
    reply(status, "application/json", body)
}

/// Exchange can have sent the message and then failed to say so. A server error is no statement
/// that it did not, whatever error code it names: Exchange has been reported to deliver a message
/// it answered `ApplicationThrottled` for. Nor is a timeout something in front of it gave, a
/// redirect, or an answer nobody can read.
#[tokio::test]
async fn an_answer_that_does_not_refuse_the_send_leaves_it_unknown() {
    let failed = r#"{"error":{"code":"ErrorInternalServerError","message":"m"}}"#;
    let busy = r#"{"error":{"code":"ErrorServerBusy","message":"m"}}"#;
    let full = r#"{"error":{"code":"ErrorQuotaExceeded","message":"m"}}"#;
    let throttled = r#"{"error":{"code":"ApplicationThrottled","message":"m"}}"#;
    check(vec![
        ("dropped", String::new(), UNKNOWN),
        ("cut short", cut_short("202 Accepted"), UNKNOWN),
        ("not json", json("202 Accepted", "<html>"), UNKNOWN),
        ("500 empty", json("500 Internal Server Error", ""), UNKNOWN),
        ("500", json("500 Internal Server Error", failed), UNKNOWN),
        (
            "500 cut short",
            cut_short("500 Internal Server Error"),
            UNKNOWN,
        ),
        ("502", json("502 Bad Gateway", ""), UNKNOWN),
        ("503 empty", json("503 Service Unavailable", ""), UNKNOWN),
        ("503 busy", json("503 Service Unavailable", busy), UNKNOWN),
        ("504", json("504 Gateway Timeout", ""), UNKNOWN),
        ("507", json("507 Insufficient Storage", full), UNKNOWN),
        (
            "503 throttled",
            json("503 Service Unavailable", throttled),
            UNKNOWN,
        ),
        (
            "503 busy with an instant",
            json("503 Service Unavailable\r\nRetry-After: 30", throttled),
            UNKNOWN,
        ),
        ("408", json("408 Request Timeout", ""), UNKNOWN),
        (
            "303",
            json("303 See Other\r\nLocation: /elsewhere", ""),
            UNKNOWN,
        ),
    ])
    .await;
}

/// A `429` says the request was turned away, so it was not carried out. A success with no body is
/// `sendMail`'s documented answer.
#[tokio::test]
async fn a_stated_refusal_is_sent_again_and_an_empty_success_is_delivered() {
    let throttled = r#"{"error":{"code":"ApplicationThrottled","message":"m"}}"#;
    check(vec![
        (
            "429",
            json("429 Too Many Requests\r\nRetry-After: 3600", throttled),
            REFUSED,
        ),
        ("202", reply("202 Accepted", "text/plain", ""), DELIVERED),
    ])
    .await;
}

/// The keywords go on a copy that is there only if the message went, so they wait for that to be
/// known and are then set: a send settled by the host's word keeps them as an answered one does.
#[tokio::test]
async fn a_lost_answer_keeps_the_keywords_of_the_copy_until_the_send_is_settled() {
    let copy = r#"{"value":[{"id":"AAMkSent1","categories":[]}]}"#;
    let (base, seen) = scripted(vec![
        String::new(),
        json("200 OK", copy),
        json("200 OK", r#"{"value":[]}"#),
        json("200 OK", r#"{"id":"AAMkSent1"}"#),
    ]);
    let keyword = Keyword::new("project-x").unwrap();
    let named = KeywordName::new(keyword.clone(), "Project X").unwrap();
    let provider = provider_at(base).with_keyword_names(vec![named]);
    let (store, _) = store_and_clock();
    let account = AccountId::try_from("acct").unwrap();
    let draft = draft().with_sent_copy_keyword(keyword);
    let worker = || WorkerId::new("w");
    submit_mail(&provider, &store, &account, worker(), TTL, &draft)
        .await
        .expect_err("the answer was lost");
    drain_outbox(&provider, &store, &account, worker(), TTL)
        .await
        .unwrap();
    assert_eq!(seen.lock().unwrap().len(), 1, "only the send, unsettled");
    let rows = store.list_pending_ops(account.clone()).await.unwrap();
    let send = rows
        .iter()
        .find(|row| row.state == PendingOpState::NeedsConfirmation)
        .unwrap();

    store
        .confirm_pending_op(account.clone(), send.id, Confirmation::Delivered)
        .await
        .unwrap();
    drain_outbox(&provider, &store, &account, worker(), TTL)
        .await
        .unwrap();

    assert_eq!(store.list_pending_ops(account).await.unwrap(), []);
    let requests = seen.lock().unwrap();
    let last = requests.last().unwrap();
    assert!(last.contains("PATCH /me/messages/AAMkSent1"), "{last}");
    assert!(last.contains(r#"{"categories":["Project X"]}"#), "{last}");
}
