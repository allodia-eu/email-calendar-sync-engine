//! Free/busy offline, turning addresses into principals and reading what comes back: a refusal
//! that reaches only part of a batch, an address two principals hold, answers that are not what
//! was asked for.

use engine_provider::{BusyUnknown, PersonBusy, Provider};
use serde_json::{Value, json};

use super::tests::{
    answer, availability, directory, listing, lookup, query, range, refused, reply, session,
};
use crate::provider::provider_test_support::{FakeExecutor, account, over};

type Requests = Vec<Vec<(&'static str, Value)>>;

fn principal(address: &str) -> Value {
    directory()["methodResponses"][0][1]["list"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| {
            p["capabilities"]["urn:ietf:params:jmap:calendars"]["calendarAddress"]
                == format!("mailto:{address}")
        })
        .unwrap()
        .clone()
}

/// A lookup the server took: the query's ids and the get that reads them back (the draft's
/// shapes; the harness refuses the query).
fn found(address: &str, id: &str, first_call: usize) -> Vec<Value> {
    vec![
        json!(["Principal/query", { "ids": [id] }, first_call.to_string()]),
        json!(["Principal/get", { "list": [principal(address)] }, (first_call + 1).to_string()]),
    ]
}

fn doc(calls: &[Value]) -> Value {
    json!({ "methodResponses": calls, "sessionState": "s" })
}

const START: &str = "2026-04-01T00:00:00Z";
const END: &str = "2026-04-02T00:00:00Z";

async fn run(
    session: Value,
    replies: Vec<Value>,
    expected: Requests,
    asked: &[&str],
) -> engine_provider::FreeBusyReport {
    let (provider, exec) = over(FakeExecutor::from_session(&session, replies).expecting(expected));
    let report = provider
        .free_busy()
        .unwrap()
        .busy_times(&account(), &query(range(START, END), asked))
        .await
        .unwrap();
    exec.all_expected_were_sent();
    report
}

#[tokio::test]
async fn a_later_refusal_leaves_earlier_answers_and_sends_only_the_refused_on() {
    // One address to a request: Bob's lookup is answered, Alice's refused, and Dave is never
    // looked up, since the server has said it will not be asked.
    let mut first = found("bob@test.local", "d", 0);
    first.truncate(2);
    let report = run(
        session(2, "P52W1D"),
        vec![
            doc(&first),
            refused(1),
            directory(),
            reply(vec![answer(&[]), answer(&[])]),
            reply(vec![answer(&[])]),
        ],
        vec![
            lookup("bob@test.local", 0),
            lookup("alice@test.local", 0),
            listing(),
            vec![availability("d", START, END), availability("c", START, END)],
            vec![availability("f", START, END)],
        ],
        &["bob@test.local", "alice@test.local", "dave@test.local"],
    )
    .await;
    assert!(
        report
            .entries()
            .iter()
            .all(|e| matches!(e.busy, PersonBusy::Answered { .. }))
    );
}

#[tokio::test]
async fn an_address_the_server_failed_on_stays_failed_beside_one_it_refused() {
    let mut calls = vec![
        json!(["error", { "type": "serverFail" }, "0"]),
        json!(["error", { "type": "invalidResultReference" }, "1"]),
    ];
    calls.extend(
        refused(1)["methodResponses"]
            .as_array()
            .unwrap()
            .iter()
            .map(|call| {
                let mut call = call.clone();
                call[2] =
                    json!((call[2].as_str().unwrap().parse::<usize>().unwrap() + 2).to_string());
                call
            }),
    );
    let mut expected = lookup("bob@test.local", 0);
    expected.extend(lookup("alice@test.local", 2));
    let report = run(
        session(16, "P52W1D"),
        vec![doc(&calls), directory(), reply(vec![answer(&[])])],
        vec![expected, listing(), vec![availability("c", START, END)]],
        &["bob@test.local", "alice@test.local"],
    )
    .await;
    assert_eq!(
        report.entries()[0].busy,
        PersonBusy::Unknown {
            reason: BusyUnknown::NotAnswered,
            server_status: Some("serverFail".to_owned())
        }
    );
    assert!(matches!(
        report.entries()[1].busy,
        PersonBusy::Answered { .. }
    ));
}

#[tokio::test]
async fn two_spellings_of_one_address_are_one_person_asked_once() {
    let report = run(
        session(16, "P52W1D"),
        vec![refused(1), directory(), reply(vec![answer(&[])])],
        vec![
            lookup("Bob@test.local", 0),
            listing(),
            vec![availability("d", START, END)],
        ],
        &["Bob@test.local", "bob@test.local"],
    )
    .await;
    assert_eq!(report.entries().len(), 1);
    assert_eq!(report.entries()[0].address.as_str(), "Bob@test.local");
    assert!(matches!(
        report.entries()[0].busy,
        PersonBusy::Answered { .. }
    ));
}

#[tokio::test]
async fn an_address_two_principals_hold_is_not_answered_for_either() {
    let mut twin = directory();
    let mut other = principal("bob@test.local");
    other["id"] = json!("zz");
    twin["methodResponses"][0][1]["list"]
        .as_array_mut()
        .unwrap()
        .push(other);
    let (provider, exec) = over(
        FakeExecutor::from_session(&session(16, "P52W1D"), vec![refused(1), twin])
            .expecting(vec![lookup("bob@test.local", 0), listing()]),
    );
    let report = provider
        .free_busy()
        .unwrap()
        .busy_times(&account(), &query(range(START, END), &["bob@test.local"]))
        .await
        .unwrap();
    exec.all_expected_were_sent();
    assert_eq!(
        report.entries()[0].busy,
        PersonBusy::Unknown {
            reason: BusyUnknown::NotAnswered,
            server_status: None
        }
    );
}

async fn one_answer(availability_reply: Value) -> PersonBusy {
    let report = run(
        session(16, "P52W1D"),
        vec![refused(1), directory(), availability_reply],
        vec![
            lookup("bob@test.local", 0),
            listing(),
            vec![availability("d", START, END)],
        ],
        &["bob@test.local"],
    )
    .await;
    report.entries()[0].busy.clone()
}

#[tokio::test]
async fn an_answer_that_is_not_the_one_asked_for_is_not_an_answer() {
    let not_answered = PersonBusy::Unknown {
        reason: BusyUnknown::NotAnswered,
        server_status: None,
    };
    // The call id is Bob's, the method is another's.
    assert_eq!(
        one_answer(doc(&[json!(["Principal/get", { "list": [] }, "0"])])).await,
        not_answered
    );
    // A `list` that is not a list.
    assert_eq!(
        one_answer(doc(&[
            json!(["Principal/getAvailability", { "list": {} }, "0"])
        ]))
        .await,
        not_answered
    );
    assert_eq!(
        one_answer(doc(&[json!(["Principal/getAvailability", {}, "0"])])).await,
        not_answered
    );
}

#[tokio::test]
async fn a_directory_that_holds_no_list_leaves_everyone_not_answered() {
    let report = run(
        session(16, "P52W1D"),
        vec![
            refused(1),
            doc(&[json!(["Principal/get", { "list": 3 }, "0"])]),
        ],
        vec![lookup("bob@test.local", 0), listing()],
        &["bob@test.local"],
    )
    .await;
    assert!(matches!(
        report.entries()[0].busy,
        PersonBusy::Unknown {
            reason: BusyUnknown::NotAnswered,
            ..
        }
    ));
}

#[tokio::test]
async fn each_piece_keeps_only_its_own_span_of_what_the_server_answered() {
    let (provider, _) = over(FakeExecutor::from_session(
        &session(16, "P1D"),
        vec![
            refused(1),
            directory(),
            reply(vec![
                answer(&[("2026-04-01T22:00:00Z", "2026-04-02T03:00:00Z", "confirmed")]),
                answer(&[]),
            ]),
        ],
    ));
    let report = provider
        .free_busy()
        .unwrap()
        .busy_times(
            &account(),
            &query(
                range("2026-04-01T00:00:00Z", "2026-04-03T00:00:00Z"),
                &["bob@test.local"],
            ),
        )
        .await
        .unwrap();
    let PersonBusy::Answered { periods, .. } = &report.entries()[0].busy else {
        panic!("answered");
    };
    assert_eq!(periods.len(), 1);
    assert_eq!(periods[0].span.end().to_string(), "2026-04-02T00:00:00Z");
}
