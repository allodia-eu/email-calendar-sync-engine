//! What a list page asks for, and how it reads the answers: in the query's order, with each
//! conversation whole or cut to its newest.

use std::sync::Arc;

use engine_core::{
    ids::{AccountId, MailboxId, ProviderKey},
    mail::{MailboxRole, Message},
};
use engine_provider::{Account, ListFolder, ListFrom, ListPage, ListState, MailList};
use serde_json::{Value, json};

use crate::{
    JmapAccount,
    provider::provider_test_support::{FakeExecutor, account, over},
};

fn jmap(responses: Vec<Value>, max_objects_in_get: usize) -> (JmapAccount, Arc<FakeExecutor>) {
    let session = json!({
        "capabilities": {
            "urn:ietf:params:jmap:core": { "maxObjectsInGet": max_objects_in_get },
            "urn:ietf:params:jmap:mail": {}
        },
        "primaryAccounts": { "urn:ietf:params:jmap:mail": "c" },
        "apiUrl": "https://jmap.test.local/api/"
    });
    let (provider, exec) = over(FakeExecutor::from_session(&session, responses));
    (JmapAccount::new(provider, account()), exec)
}

fn email(id: &str, thread: &str) -> Value {
    json!({ "id": id, "threadId": thread, "mailboxIds": { "a": true } })
}

fn response(calls: Vec<(&str, Value)>) -> Value {
    let calls: Vec<Value> = calls
        .into_iter()
        .enumerate()
        .map(|(n, (method, result))| json!([method, result, n.to_string()]))
        .collect();
    json!({ "methodResponses": calls })
}

/// The first request's answer: `rows` in the query's order, their messages in the reverse, the
/// mailbox `a`, and `threads` where the page asks for conversations.
fn page(rows: &[(&str, &str)], threads: Option<Value>) -> Value {
    let ids: Vec<&str> = rows.iter().map(|(id, _)| *id).collect();
    let read: Vec<Value> = rows.iter().rev().map(|(id, t)| email(id, t)).collect();
    let query = json!({ "queryState": "q7", "position": 4, "ids": ids, "total": 9 });
    let folders = json!([{ "id": "a", "role": "inbox" }, { "id": "b", "role": null }]);
    let mut calls = vec![
        ("Email/query", query),
        ("Email/get", json!({ "state": "s", "list": read })),
        ("Mailbox/get", json!({ "state": "m", "list": folders })),
    ];
    if let Some(threads) = threads {
        calls.push(("Thread/get", json!({ "state": "t", "list": threads })));
    }
    response(calls)
}

fn inbox() -> MailboxId {
    MailboxId::try_from("a").unwrap()
}

async fn ask(jmap: &JmapAccount, list: &MailList, limit: u32) -> ListPage {
    let queries = jmap.mail_queries().unwrap();
    queries
        .page(list, &ListFrom::Position(4), limit)
        .await
        .unwrap()
}

fn ids(messages: &[Message]) -> Vec<&str> {
    messages.iter().map(|m| m.id.key().as_str()).collect()
}

fn calls(exec: &FakeExecutor, request: usize) -> Vec<Value> {
    let requests = exec.requests.lock().unwrap();
    requests[request]["methodCalls"].as_array().unwrap().clone()
}

#[tokio::test]
async fn a_page_of_messages_is_one_request_and_keeps_the_querys_order() {
    let (jmap, exec) = jmap(vec![page(&[("e2", "t1"), ("e1", "t2")], None)], 500);
    let page = ask(&jmap, &MailList::messages(inbox()), 50).await;
    assert_eq!(ids(&page.messages), ["e2", "e1"]);
    assert_eq!((page.position, page.total), (4, Some(9)));
    assert_eq!(page.state, Some(ListState::new("q7")));
    assert_eq!(page.threads, []);
    let folder = |id: &str, role| ListFolder {
        id: MailboxId::try_from(id).unwrap(),
        role,
    };
    let inbox = folder("a", Some(MailboxRole::Inbox));
    assert_eq!(page.folders, [inbox, folder("b", None)]);

    assert_eq!(exec.request_count(), 1);
    let sent = calls(&exec, 0);
    assert_eq!(sent.len(), 3);
    assert_eq!(
        sent[0][1],
        json!({
            "accountId": "c",
            "filter": { "inMailbox": "a" },
            "sort": [{ "property": "receivedAt", "isAscending": false }],
            "collapseThreads": false,
            "position": 4,
            "limit": 50,
            "calculateTotal": true,
        })
    );
    assert_eq!(sent[1][1]["#ids"]["path"], "/ids");
}

#[tokio::test]
async fn a_page_after_a_message_names_it_as_the_anchor() {
    let (jmap, exec) = jmap(vec![page(&[("e1", "t1")], None)], 500);
    let after = ListFrom::After(ProviderKey::new("e9").unwrap());
    let queries = jmap.mail_queries().unwrap();
    let list = MailList::messages(inbox());
    let page = queries.page(&list, &after, 50).await.unwrap();
    assert_eq!((page.position, page.from_top), (4, false));
    let query = &calls(&exec, 0)[0][1];
    assert_eq!(
        (&query["anchor"], &query["anchorOffset"]),
        (&json!("e9"), &json!(1))
    );
    assert_eq!(query.get("position"), None);
}

#[tokio::test]
async fn a_page_after_a_message_that_is_gone_is_the_first_page_and_says_so() {
    let gone = json!({ "methodResponses": [
        ["error", { "type": "anchorNotFound" }, "0"],
        ["error", { "type": "invalidResultReference" }, "1"],
        ["Mailbox/get", { "state": "m", "list": [] }, "2"],
    ] });
    let (jmap, exec) = jmap(vec![gone, page(&[("e1", "t1")], None)], 500);
    let after = ListFrom::After(ProviderKey::new("e9").unwrap());
    let queries = jmap.mail_queries().unwrap();
    let list = MailList::messages(inbox());
    let page = queries.page(&list, &after, 50).await.unwrap();
    assert!(page.from_top);
    assert_eq!(ids(&page.messages), ["e1"]);
    let query = &calls(&exec, 1)[0][1];
    assert_eq!((&query["position"], query.get("anchor")), (&json!(0), None));
}

/// The rows are read by reference to the query, so a longer page would have its `Email/get`
/// refused.
#[tokio::test]
async fn a_page_asks_for_no_more_rows_than_one_get_carries() {
    let (jmap, exec) = jmap(vec![page(&[], None)], 20);
    ask(&jmap, &MailList::messages(inbox()), 50).await;
    assert_eq!(calls(&exec, 0)[0][1]["limit"], 20);
}

#[tokio::test]
async fn a_row_carries_its_whole_conversation() {
    // `e2` was destroyed between the two requests, and is counted as the server did.
    let threads = json!([
        { "id": "t2", "emailIds": ["e4"] },
        { "id": "t1", "emailIds": ["e1", "e2", "e3"] }
    ]);
    let rest = json!({ "state": "s", "list": [email("e1", "t1")], "notFound": ["e2"] });
    let responses = vec![
        page(&[("e3", "t1"), ("e4", "t2")], Some(threads)),
        response(vec![("Email/get", rest)]),
    ];
    let (jmap, exec) = jmap(responses, 500);
    let page = ask(&jmap, &MailList::conversations(inbox()), 50).await;
    let read: Vec<(&str, usize, Vec<&str>)> = page
        .threads
        .iter()
        .map(|thread| (thread.id.as_str(), thread.size, ids(&thread.members)))
        .collect();
    assert_eq!(read, [("t1", 3, vec!["e1", "e3"]), ("t2", 1, vec!["e4"])]);

    assert_eq!(calls(&exec, 0)[0][1]["collapseThreads"], true);
    let threads = &calls(&exec, 0)[3];
    assert_eq!(threads[1]["#ids"]["path"], "/list/*/threadId");
    assert_eq!(calls(&exec, 1)[0][1]["ids"], json!(["e1", "e2"]));
}

#[tokio::test]
async fn members_are_read_in_as_many_requests_as_the_server_needs() {
    let members: Vec<String> = (0..6).map(|n| format!("e{n}")).collect();
    let threads = json!([{ "id": "t1", "emailIds": members }]);
    let read = |ids: &[String]| {
        let list: Vec<Value> = ids.iter().map(|id| email(id, "t1")).collect();
        response(vec![("Email/get", json!({ "state": "s", "list": list }))])
    };
    let responses = vec![
        page(&[("e5", "t1")], Some(threads)),
        read(&members[..2]),
        read(&members[2..4]),
        read(&members[4..5]),
    ];
    let (jmap, exec) = jmap(responses, 2);
    let page = ask(&jmap, &MailList::conversations(inbox()), 50).await;
    assert_eq!(ids(&page.threads[0].members), members);
    assert_eq!(exec.request_count(), 4);
}

#[tokio::test]
async fn a_very_long_conversation_has_its_newest_and_the_row_itself() {
    let members: Vec<String> = (0..6_000).map(|n| format!("e{n}")).collect();
    let threads = json!([{ "id": "t1", "emailIds": members }]);
    let newest: Vec<Value> = members[1_000..].iter().map(|id| email(id, "t1")).collect();
    let responses = vec![
        // The row is the oldest: the newer ones are in another mailbox.
        page(&[("e0", "t1")], Some(threads)),
        response(vec![("Email/get", json!({ "state": "s", "list": newest }))]),
    ];
    let (jmap, exec) = jmap(responses, 10_000);
    let page = ask(&jmap, &MailList::conversations(inbox()), 50).await;
    let thread = &page.threads[0];
    assert_eq!((thread.size, thread.members.len()), (6_000, 5_001));
    assert_eq!(ids(&thread.members)[..2], ["e0", "e1000"]);
    let asked = calls(&exec, 1)[0][1]["ids"].as_array().unwrap().len();
    assert_eq!(asked, 5_000);
}

/// One message nobody can read, filed nowhere, costs neither the page nor its conversation.
#[tokio::test]
async fn what_cannot_be_read_is_named_and_the_rest_is_listed() {
    let filed_nowhere = |id: &str| json!({ "id": id, "threadId": "t1", "mailboxIds": {} });
    let threads = json!([
        { "id": "t1", "emailIds": ["e1", "e2", "e3"] },
        { "id": "t2", "emailIds": ["e4"] }
    ]);
    let mut first = page(&[("e3", "t1"), ("e4", "t2"), ("e5", "t3")], Some(threads));
    first["methodResponses"][1][1]["list"][0] = filed_nowhere("e5");
    let rest = json!({ "state": "s", "list": [email("e1", "t1"), filed_nowhere("e2")] });
    let (jmap, _) = jmap(vec![first, response(vec![("Email/get", rest)])], 500);
    let page = ask(&jmap, &MailList::conversations(inbox()), 50).await;
    assert_eq!(ids(&page.messages), ["e3", "e4"]);
    let thread = &page.threads[0];
    assert_eq!((ids(&thread.members), thread.size), (vec!["e1", "e3"], 3));
    let unreadable: Vec<&str> = page.unreadable.iter().map(ProviderKey::as_str).collect();
    assert_eq!(unreadable, ["e5", "e2"]);
}

/// `ids: null` over `maxObjectsInGet` is refused as a whole call (RFC 8620 §5.1), beside a list
/// that was answered.
#[tokio::test]
async fn an_account_with_more_mailboxes_than_one_get_carries_still_has_its_list() {
    let mut first = page(&[("e1", "t1")], None);
    first["methodResponses"][2] = json!(["error", { "type": "requestTooLarge" }, "2"]);
    let mailboxes = json!([{ "id": "a", "name": "Inbox", "role": "inbox" }]);
    let query = json!({ "queryState": "q", "position": 0, "ids": ["a"], "total": 1 });
    let folders = response(vec![
        ("Mailbox/query", query),
        ("Mailbox/get", json!({ "state": "m", "list": mailboxes })),
    ]);
    let (jmap, _) = jmap(vec![first, folders], 500);
    let page = ask(&jmap, &MailList::messages(inbox()), 50).await;
    assert_eq!(ids(&page.messages), ["e1"]);
    assert_eq!(page.folders[0].role, Some(MailboxRole::Inbox));
}

#[tokio::test]
async fn a_refused_query_is_the_pages_failure() {
    let refused = json!({ "methodResponses": [["error", { "type": "serverFail" }, "0"]] });
    let (jmap, _) = jmap(vec![refused], 500);
    let queries = jmap.mail_queries().unwrap();
    let error = queries
        .page(&MailList::messages(inbox()), &ListFrom::Position(0), 50)
        .await;
    assert!(error.unwrap_err().class().is_retryable());
}

/// Ids are unique within one JMAP account only (RFC 8620 §1.2): two stores hold a message `e1` of
/// a conversation `t1` in a mailbox `a`, and each list shows its own, however the reads interleave.
#[tokio::test]
async fn two_stores_with_the_same_ids_never_show_each_others_mail() {
    let named = |id: &str, sender: &str| {
        let mut email = email(id, "t1");
        email["subject"] = json!(sender);
        email
    };
    let store = |login: &str, target: &str, role: &str, rows: usize| {
        let session = json!({
            "capabilities": {
                "urn:ietf:params:jmap:core": { "maxObjectsInGet": 500 },
                "urn:ietf:params:jmap:mail": {}
            },
            "primaryAccounts": { "urn:ietf:params:jmap:mail": target },
            "apiUrl": "https://jmap.test.local/api/"
        });
        let threads = json!([{ "id": "t1", "emailIds": ["e0", "e1"] }]);
        let mut first = page(&[("e1", "t1")], Some(threads));
        first["methodResponses"][1][1]["list"] = json!([named("e1", login)]);
        first["methodResponses"][2][1]["list"] = json!([{ "id": "a", "role": role }]);
        let rest = json!({ "state": "s", "list": [named("e0", login)] });
        let one = [first, response(vec![("Email/get", rest)])];
        let answers = one.iter().cloned().cycle().take(rows * 2).collect();
        let (provider, exec) = over(FakeExecutor::from_session(&session, answers));
        let account = AccountId::try_from(login).unwrap();
        (JmapAccount::new(provider, account), exec)
    };
    let (alice, asked_alice) = store("alice", "c", "inbox", 2);
    let (bob, asked_bob) = store("bob", "d", "archive", 2);
    let list = MailList::conversations(inbox());
    for _ in 0..2 {
        for (jmap, login, role) in [
            (&alice, "alice", MailboxRole::Inbox),
            (&bob, "bob", MailboxRole::Archive),
        ] {
            let page = ask(jmap, &list, 50).await;
            assert_eq!(ids(&page.messages), ["e1"]);
            assert_eq!(ids(&page.threads[0].members), ["e0", "e1"]);
            for message in page.messages.iter().chain(&page.threads[0].members) {
                assert_eq!(message.envelope.subject.as_deref(), Some(login));
            }
            assert_eq!(page.folders[0].role, Some(role));
        }
    }
    for (exec, target) in [(asked_alice, "c"), (asked_bob, "d")] {
        assert_eq!(exec.request_count(), 4);
        for call in (0..4).flat_map(|request| calls(&exec, request)) {
            assert_eq!(call[1]["accountId"], target);
        }
    }
}
