//! The shared suite over a scripted server, the requests a page takes, and what a server may do
//! that the suite cannot ask of every answerer.

use std::{path::Path, sync::Arc};

use engine_api::{ApiError, Engine};
use engine_core::{
    error::FailureClass,
    ids::AccountId,
    sync::{JmapDataType, StampedCursor, SyncScope, SyncState},
};
use engine_provider::query_page;
use engine_search::{
    ContinuationError, MailListQuery, MailSource, Onward, PageRequest, QueryPage, SourceCoverage,
    conformance::{MAILBOXES, Mail, World, run_all, run_bounded, run_copy},
};
use engine_store::{
    ManualClock,
    contract::{commit_mail, commit_mailboxes},
};
use serde_json::json;
use store_sqlite::SqliteStore;

use super::*;
use crate::JmapProvider;

#[path = "account_keyset_server.rs"]
mod server;
#[path = "account_keyset_store_tests.rs"]
mod with_a_store;
use server::ListServer;

type Answer = Result<QueryPage, ContinuationError>;

fn email(id: &str, received_at: impl Into<Value>, mailboxes: &[&str]) -> Value {
    let filed: Map<String, Value> = mailboxes
        .iter()
        .map(|m| ((*m).to_owned(), true.into()))
        .collect();
    json!({
        "id": id,
        "threadId": format!("t-{id}"),
        "mailboxIds": filed,
        "keywords": {},
        "size": 100,
        "receivedAt": received_at.into(),
        "messageId": [format!("{id}@example.com")],
        "from": [{ "name": "Alice", "email": "alice@example.com" }],
        "subject": id,
        "preview": "…",
        "hasAttachment": false,
    })
}

/// The server that has `account`'s mail in `world`.
fn server_of(world: &World, account: &AccountId, max_objects_in_get: usize) -> ListServer {
    let mail = world.mail(account);
    let mail = mail
        .iter()
        .map(|m| email(&m.key, m.received_at.clone(), &m.mailboxes));
    let mut server = ListServer::new(mail.collect(), max_objects_in_get);
    server.fails = MAILBOXES.to_vec();
    server.fails.retain(|id| {
        let mailbox = (*id).try_into().unwrap();
        !world.answers(&MailSource::new(account.clone(), mailbox))
    });
    server.refuses = world.failure(account).map(|class| match class {
        FailureClass::Permanent => 404,
        FailureClass::Authentication => 401,
        _ => 503,
    });
    server
}

fn jmap(server: &Arc<ListServer>, account: &AccountId) -> JmapAccount {
    let provider = JmapProvider::with_executor(Box::new(server.clone()));
    JmapAccount::new(provider, account.clone())
}

/// The accounts of `query` that have a server.
fn accounts_of(
    world: &World,
    query: &MailListQuery,
    max_objects_in_get: usize,
) -> Vec<JmapAccount> {
    let mut ids: Vec<&AccountId> = query.sources.iter().map(|s| &s.account).collect();
    ids.dedup();
    ids.retain(|id| world.serves(id));
    let server = |id| server_of(world, id, max_objects_in_get);
    let accounts = ids.into_iter().map(|id| jmap(&Arc::new(server(id)), id));
    accounts.collect()
}

fn as_given(accounts: &[JmapAccount]) -> Vec<&dyn Account> {
    accounts.iter().map(|a| a as &dyn Account).collect()
}

async fn from_servers(
    world: &World,
    query: &MailListQuery,
    request: &PageRequest,
    ties: TieBound,
    max_objects_in_get: usize,
) -> Answer {
    let accounts = accounts_of(world, query, max_objects_in_get);
    query_page(&as_given(&accounts), query, request, ties).await
}

async fn from_jmap(world: &World, query: &MailListQuery, request: &PageRequest) -> Answer {
    from_servers(world, query, request, TieBound::default(), 500).await
}

/// The store at `path` as finished passes over what `world` answers leave it, by scopes that hold a
/// mailbox each where it does not answer for all of an account.
async fn fill(path: &Path, world: &World, query: &MailListQuery, now: UtcDateTime) {
    let store = SqliteStore::open(path, ManualClock::new(now)).unwrap();
    let mut accounts: Vec<&AccountId> = query.sources.iter().map(|s| &s.account).collect();
    accounts.dedup();
    for account in accounts {
        let jmap = |data_type| SyncScope::JmapType {
            account: account.clone(),
            data_type,
        };
        commit_mailboxes(&store, &jmap(JmapDataType::Mailbox), &MAILBOXES).await;
        let held = world.held(account);
        let end = |windows| StampedCursor::new(SyncState::new("s"), windows).to_state();
        let mail = world.mail(account);
        let own = MAILBOXES.map(|id| MailSource::new(account.clone(), id.try_into().unwrap()));
        if own.iter().all(|source| world.answers(source)) {
            let mail = mail.iter().map(Mail::message).collect();
            commit_mail(&store, &jmap(JmapDataType::Email), mail, Some(&end(held))).await;
            continue;
        }
        for source in own.into_iter().filter(|source| world.answers(source)) {
            let id = source.mailbox.as_str();
            let filed = mail.iter().filter(|mail| mail.mailboxes.contains(&id));
            let window = held.window_for(&source.mailbox).into();
            let scope = SyncScope::GraphFolder {
                account: account.clone(),
                folder: source.mailbox.clone(),
            };
            let filed = filed.map(Mail::message).collect();
            commit_mail(&store, &scope, filed, Some(&end(window))).await;
        }
    }
}

fn refused(answer: Result<QueryPage, ApiError>) -> Answer {
    answer.map_err(|error| match error {
        ApiError::Continuation(refused) => refused,
        other => panic!("{other}"),
    })
}

/// The store's answer, by an engine that opens its file anew for each page.
async fn from_store(world: &World, query: &MailListQuery, request: &PageRequest) -> Answer {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mail.sqlite");
    fill(&path, world, query, request.now).await;
    let engine = Engine::open(&path).unwrap();
    refused(engine.query_mail(query, request).await)
}

fn three() -> TieBound {
    TieBound(NonZeroU32::new(3).unwrap())
}

#[tokio::test]
async fn a_jmap_server_answers_as_the_rule_says() {
    assert_eq!(run_all(from_jmap).await, 15);
}

#[tokio::test]
async fn a_list_goes_from_the_store_to_the_server_and_back() {
    assert_eq!(run_copy(from_store, from_jmap).await, 4);
    assert_eq!(run_copy(from_store, from_store_without_an_end).await, 4);
}

async fn from_store_without_an_end(
    world: &World,
    query: &MailListQuery,
    request: &PageRequest,
) -> Answer {
    from_store(&world.whole(), query, request).await
}

#[tokio::test]
async fn more_mail_in_one_second_than_is_read_stops_the_list_above_it() {
    let bounded = async |world: &World, query: &MailListQuery, request: &PageRequest| {
        from_servers(world, query, request, three(), 500).await
    };
    assert_eq!(run_bounded(bounded, from_jmap).await, 4);
    assert_eq!(run_bounded(bounded, from_store).await, 4);
}

/// A second over the server's own limit is one no bound goes on from: the other account's mail is
/// given without it.
#[tokio::test]
async fn a_second_over_the_servers_own_limit_is_not_waited_for() {
    let noon = |id: &str| email(id, "2026-03-05T12:00:00Z", &["inbox"]);
    let crowded = Arc::new(ListServer::new(["t1", "t2", "t3"].map(noon).into(), 3));
    let other = Arc::new(ListServer::new(a_message_a_day(), 500));
    let b: AccountId = "b".try_into().unwrap();
    let accounts = [jmap(&crowded, &id()), jmap(&other, &b)];
    let source = |account: AccountId| MailSource::new(account, "inbox".try_into().unwrap());
    let query = MailListQuery::newest([source(id()), source(b)]);
    let ask = async |bound: u32| {
        let ties = TieBound(NonZeroU32::new(bound).unwrap());
        query_page(&as_given(&accounts), &query, &first(9), ties)
            .await
            .unwrap()
    };
    let stopped = |bound, rest| SourceCoverage::StopsAt {
        at: "2026-03-05T12:00:00Z".parse().unwrap(),
        bound,
        rest,
    };
    let page = ask(1).await;
    assert_eq!(listed(&page), ["d09", "d08", "d07", "d06"]);
    assert_eq!(page.coverage[&source(id())], stopped(1, Rest::Elsewhere));
    assert_eq!(
        (page.onward, page.reaches_above),
        (Onward::Elsewhere, false)
    );
    let page = ask(256).await;
    assert_eq!(page.rows.len(), 9);
    assert_eq!(page.coverage[&source(id())], stopped(2, Rest::Nowhere));
    assert_eq!((page.onward, page.reaches_above), (Onward::Ended, true));
}

fn id() -> AccountId {
    "a".try_into().unwrap()
}

fn inbox() -> MailListQuery {
    list_of("inbox")
}

fn list_of(mailbox: &str) -> MailListQuery {
    MailListQuery::newest([MailSource::new(id(), mailbox.try_into().unwrap())])
}

fn first(limit: u32) -> PageRequest {
    let now = "2026-04-01T12:00:00Z".parse().unwrap();
    PageRequest::first(NonZeroU32::new(limit).unwrap(), now)
}

async fn ask(server: &Arc<ListServer>, query: &MailListQuery, request: &PageRequest) -> QueryPage {
    let account = jmap(server, &id());
    query_page(&[&account], query, request, TieBound::default())
        .await
        .unwrap()
}

fn listed(page: &QueryPage) -> Vec<&str> {
    page.rows.iter().map(|row| row.mail.key.as_str()).collect()
}

fn coverage(page: &QueryPage) -> SourceCoverage {
    *page.coverage.values().next().unwrap()
}

/// One message a day, `d09` the newest.
fn a_message_a_day() -> Vec<Value> {
    (1..=9)
        .map(|day| {
            let at = format!("2026-03-{day:02}T09:00:00Z");
            email(&format!("d{day:02}"), at, &["inbox"])
        })
        .collect()
}

#[tokio::test]
async fn a_page_is_one_request_and_two_only_where_it_ends_inside_a_second() {
    let mut mail = a_message_a_day();
    mail.push(email("d05b", "2026-03-05T09:00:00Z", &["inbox"]));
    let server = Arc::new(ListServer::new(mail, 500));
    let sent = || std::mem::take(&mut *server.requests.lock().unwrap());
    let query = |filter: Value, limit: u32| {
        json!({
            "accountId": "c",
            "filter": filter,
            "sort": [{ "property": "receivedAt", "isAscending": false }],
            "limit": limit,
        })
    };
    let calls = |request: &Value| -> Vec<(String, Value)> {
        let calls = request["methodCalls"].as_array().unwrap().iter();
        calls
            .map(|call| (call[0].as_str().unwrap().to_owned(), call[1].clone()))
            .collect()
    };

    let page = ask(&server, &inbox(), &first(3)).await;
    assert_eq!(listed(&page), ["d09", "d08", "d07"]);
    assert_eq!(page.total, Some(10));
    let requests = sent();
    assert_eq!(requests.len(), 1);
    let read = calls(&requests[0]);
    let methods: Vec<&str> = read.iter().map(|(method, _)| method.as_str()).collect();
    assert_eq!(methods, ["Mailbox/get", "Email/query", "Email/get"]);
    assert_eq!(read[1].1, query(json!({ "inMailbox": "inbox" }), 4));
    assert_eq!(read[2].1["properties"], json!(ROW));

    // The rest of the second the page ended in, and the mail before it. This page ends between
    // two messages of one second, which are then read by themselves.
    let page = ask(&server, &inbox(), &first(2).after(page.next.unwrap())).await;
    assert_eq!(listed(&page), ["d06", "d05b"]);
    let requests = sent();
    assert_eq!(requests.len(), 2);
    let read = calls(&requests[0]);
    let (second, next) = ("2026-03-07T09:00:00Z", "2026-03-07T09:00:01Z");
    let within = json!({ "inMailbox": "inbox", "after": second, "before": next });
    assert_eq!(read[1].1, query(within, 257));
    let before = json!({ "inMailbox": "inbox", "before": second });
    assert_eq!(read[3].1, query(before, 3));
    let read = calls(&requests[1]);
    let (second, next) = ("2026-03-05T09:00:00Z", "2026-03-05T09:00:01Z");
    let within = json!({ "inMailbox": "inbox", "after": second, "before": next });
    assert_eq!(read[0].1, query(within, 257));
    assert_eq!(read.len(), 2);

    let page = ask(&server, &inbox(), &first(9).after(page.next.unwrap())).await;
    assert_eq!(listed(&page), ["d05", "d04", "d03", "d02", "d01"]);
    assert_eq!(sent().len(), 1);
    assert_eq!(page.next, None);
}

#[tokio::test]
async fn a_refused_continuation_asks_the_server_nothing() {
    let server = Arc::new(ListServer::new(a_message_a_day(), 500));
    let next = ask(&server, &inbox(), &first(2)).await.next.unwrap();
    server.requests.lock().unwrap().clear();
    let account = jmap(&server, &id());
    let archive = first(2).after(next);
    let ties = TieBound::default();
    let refused = query_page(&[&account], &list_of("archive"), &archive, ties).await;
    assert_eq!(refused, Err(ContinuationError::OtherQuery));
    assert!(server.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_server_that_gives_less_than_asked_makes_short_pages_and_loses_nothing() {
    for (cap, max_objects_in_get) in [(Some(3), 500), (None, 3), (Some(1), 500), (None, 1)] {
        let mut server = ListServer::new(a_message_a_day(), max_objects_in_get);
        server.query_cap = cap;
        let server = Arc::new(server);
        let mut request = first(50);
        let mut read = Vec::new();
        let mut last = None;
        for _ in 0..20 {
            let page = ask(&server, &inbox(), &request).await;
            last = Some(coverage(&page));
            read.extend(listed(&page).into_iter().map(str::to_owned));
            let more = page.more();
            request.continuation = page.next;
            if !more {
                break;
            }
        }
        let all = [
            "d09", "d08", "d07", "d06", "d05", "d04", "d03", "d02", "d01",
        ];
        if cap == Some(1) || max_objects_in_get == 1 {
            // One at a time leaves no way to know a second was read whole: it says so and stops.
            assert!(read.len() < all.len());
            assert_ne!(last, Some(SourceCoverage::Whole));
        } else {
            assert_eq!(read, all, "{cap:?} {max_objects_in_get}");
            assert_eq!(request.continuation, None);
        }
    }
}

#[tokio::test]
async fn arrivals_within_a_second_keep_their_own_order() {
    let mail = [
        ("a", "2026-03-05T09:00:00.250Z"),
        ("b", "2026-03-05T09:00:00Z"),
        ("c", "2026-03-05T09:00:00.750Z"),
        ("d", "2026-03-05T09:00:01Z"),
    ];
    let mail = mail.map(|(id, at)| email(id, at, &["inbox"]));
    let server = Arc::new(ListServer::new(mail.to_vec(), 500));
    let mut request = first(1);
    for expected in ["d", "c", "a", "b"] {
        let page = ask(&server, &inbox(), &request).await;
        assert_eq!(listed(&page), [expected]);
        request.continuation = page.next;
    }
    assert_eq!(request.continuation, None);
}

fn named(page: &QueryPage) -> Vec<&str> {
    let named = page.unreadable.iter();
    named.map(|(_, key)| key.as_str()).collect()
}

#[tokio::test]
async fn a_message_that_cannot_be_read_is_named_and_does_not_hold_the_list_up() {
    let mut mail = a_message_a_day();
    // `d08` is filed in a mailbox with no id, and `d01` has no arrival.
    mail[7]["mailboxIds"] = json!({ "inbox": true, "": true });
    mail[0].as_object_mut().unwrap().remove("receivedAt");
    let server = Arc::new(ListServer::new(mail, 500));
    let page = ask(&server, &inbox(), &first(2)).await;
    assert_eq!((listed(&page), named(&page)), (vec!["d09"], vec!["d08"]));
    assert!(page.more(), "a short page is not the last");
    let page = ask(&server, &inbox(), &first(9).after(page.next.unwrap())).await;
    assert_eq!(listed(&page), ["d07", "d06", "d05", "d04", "d03", "d02"]);
    assert_eq!((named(&page), &page.next), (vec!["d01"], &None));
}

/// Without one arrival there is no place to go on from, and an empty page with more after it would
/// be asked for again and again.
#[tokio::test]
async fn a_server_that_dates_nothing_fails_rather_than_standing_still() {
    let mut mail = a_message_a_day();
    for message in &mut mail {
        message["receivedAt"] = Value::Null;
    }
    let server = Arc::new(ListServer::new(mail, 500));
    let page = ask(&server, &inbox(), &first(2)).await;
    assert!(
        matches!(
            coverage(&page),
            SourceCoverage::Unavailable(Unavailable::Failed { .. })
        ),
        "{:?}",
        page.coverage
    );
    assert!(!page.more());
}

#[tokio::test]
async fn a_mailbox_the_account_does_not_have_is_an_answer_of_its_own() {
    let server = Arc::new(ListServer::new(a_message_a_day(), 500));
    let page = ask(&server, &list_of("gone"), &first(2)).await;
    assert_eq!(
        coverage(&page),
        SourceCoverage::Unavailable(Unavailable::NoSuchMailbox)
    );
    assert!(!page.more());
}

#[tokio::test]
async fn an_account_that_fails_or_is_not_given_says_which() {
    let mut server = ListServer::new(a_message_a_day(), 500);
    server.fails = vec!["inbox"];
    let page = ask(&Arc::new(server), &inbox(), &first(2)).await;
    assert_eq!(
        coverage(&page),
        SourceCoverage::Unavailable(Unavailable::Failed {
            class: FailureClass::Retryable,
            retry_after: None,
        })
    );
    let page = query_page(&[], &inbox(), &first(2), TieBound::default()).await;
    assert_eq!(
        coverage(&page.unwrap()),
        SourceCoverage::Unavailable(Unavailable::NotServed)
    );
}

/// The row is the one a store has of the message, so a list does not change its looks where one
/// answerer takes over from the other.
#[tokio::test]
async fn a_row_is_what_a_sync_would_have_stored() {
    let mut message = email("m1", "2026-03-05T09:00:00Z", &["inbox"]);
    message["keywords"] = json!({ "$seen": true, "project": true });
    message[crate::mail::IMPORTANCE_HEADER] = json!("high");
    message["to"] = json!([{ "email": "bob@example.com" }]);
    let whole = crate::mail::message_from_json(&message).unwrap();
    let server = Arc::new(ListServer::new(vec![message], 500));
    let page = ask(&server, &inbox(), &first(1)).await;
    assert_eq!(page.rows, [MailListRow::project(&id(), &whole)]);
}
