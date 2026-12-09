//! Free/busy offline: the requests sent, with the answers the Stalwart harness gave
//! (`tests/fixtures/principal_*.json`), and the rules over them. The fake executor is told which
//! requests to expect, so a wrong method, argument or batching fails here and not only live.

use engine_core::{
    calendar::{BusyKind, UtcRange},
    time::UtcDateTime,
};
use engine_provider::{BusyUnknown, CalendarAddress, FreeBusyQuery, PersonBusy, Provider};
use serde_json::{Value, json};

use crate::provider::provider_test_support::{FakeExecutor, account, fixture, over};

pub(super) fn at(text: &str) -> UtcDateTime {
    UtcDateTime::parse_rfc3339(text).unwrap()
}

pub(super) fn range(start: &str, end: &str) -> UtcRange {
    UtcRange::new(at(start), at(end)).unwrap()
}

pub(super) fn who(address: &str) -> CalendarAddress {
    CalendarAddress::parse(address).unwrap()
}

pub(super) fn query(range: UtcRange, addresses: &[&str]) -> FreeBusyQuery {
    FreeBusyQuery::new(range, addresses.iter().map(|a| who(a))).unwrap()
}

/// Alice's session on the harness, with the calls one request may hold and the longest span one
/// availability call may ask about set as asked.
pub(super) fn session(max_calls: u64, longest: &str) -> Value {
    let mut doc = fixture("session_shared_accounts.json");
    doc["capabilities"]["urn:ietf:params:jmap:core"]["maxCallsInRequest"] = json!(max_calls);
    doc["accounts"]["c"]["accountCapabilities"]["urn:ietf:params:jmap:principals:availability"]["maxAvailabilityDuration"] =
        json!(longest);
    doc
}

/// What the harness answers to `pairs` lookups it refuses: its `Principal/query` is `forbidden`
/// (the administrator disabled directory queries) and the `Principal/get` that reads the ids back
/// cannot resolve its reference, for each address in turn.
pub(super) fn refused(pairs: usize) -> Value {
    let captured = fixture("principal_lookup_refused_response.json");
    let (query, get) = (
        captured["methodResponses"][0].clone(),
        captured["methodResponses"][1].clone(),
    );
    let calls: Vec<Value> = (0..pairs)
        .flat_map(|pair| {
            let mut query = query.clone();
            query[2] = json!((pair * 2).to_string());
            let mut get = get.clone();
            get[2] = json!((pair * 2 + 1).to_string());
            [query, get]
        })
        .collect();
    json!({ "methodResponses": calls, "sessionState": captured["sessionState"] })
}

pub(super) fn directory() -> Value {
    fixture("principal_get_directory_response.json")
}

/// The request `Principal/query` + `Principal/get` makes for each address, the way the adapter
/// first tries to turn it into a principal.
pub(super) fn lookup(address: &str, call: usize) -> Vec<(&'static str, Value)> {
    let query = call.to_string();
    vec![
        (
            "Principal/query",
            json!({ "accountId": "c", "filter": { "calendarAddress": address } }),
        ),
        (
            "Principal/get",
            json!({
                "accountId": "c",
                "properties": ["id", "type", "name", "capabilities"],
                "#ids": { "resultOf": query, "name": "Principal/query", "path": "/ids" },
            }),
        ),
    ]
}

pub(super) fn listing() -> Vec<(&'static str, Value)> {
    vec![(
        "Principal/get",
        json!({
            "accountId": "c",
            "ids": null,
            "properties": ["id", "type", "name", "capacity", "capabilities"],
        }),
    )]
}

pub(super) fn availability(id: &str, start: &str, end: &str) -> (&'static str, Value) {
    (
        "Principal/getAvailability",
        json!({
            "accountId": "c", "id": id, "utcStart": start, "utcEnd": end, "showDetails": false
        }),
    )
}

pub(super) fn answer(periods: &[(&str, &str, &str)]) -> Value {
    json!({ "list": periods.iter().map(|(start, end, status)| json!({
        "utcStart": start, "utcEnd": end, "busyStatus": status, "event": null, "accountId": null
    })).collect::<Vec<_>>() })
}

pub(super) fn reply(calls: Vec<Value>) -> Value {
    let methods: Vec<Value> = calls
        .into_iter()
        .enumerate()
        .map(|(index, call)| {
            let name = if call.get("type").is_some() {
                "error"
            } else {
                "Principal/getAvailability"
            };
            json!([name, call, index.to_string()])
        })
        .collect();
    json!({ "methodResponses": methods, "sessionState": "s" })
}

#[tokio::test]
async fn an_account_without_the_availability_capability_cannot_ask() {
    let (provider, _) = over(FakeExecutor::new(vec![]));
    assert!(provider.free_busy().is_none());
    assert!(provider.rooms().is_none());
    let (provider, _) = over(FakeExecutor::from_session(&session(16, "P52W1D"), vec![]));
    assert!(provider.free_busy().is_some());
    assert!(provider.rooms().is_some());
    // Principals without the availability extension list rooms and ask nobody.
    let mut doc = session(16, "P52W1D");
    doc["capabilities"]
        .as_object_mut()
        .unwrap()
        .remove("urn:ietf:params:jmap:principals:availability");
    let (provider, _) = over(FakeExecutor::from_session(&doc, vec![]));
    assert!(provider.free_busy().is_none());
    assert!(provider.rooms().is_some());
}

#[tokio::test]
async fn a_refused_query_falls_back_to_the_directory_and_asks_by_explicit_id() {
    let window = range("2026-03-18T00:00:00Z", "2026-04-02T00:00:00Z");
    let (start, end) = ("2026-03-18T00:00:00Z", "2026-04-02T00:00:00Z");
    let asked = ["Bob@test.local", "alice@test.local", "nobody@test.local"];
    let mut first = lookup("Bob@test.local", 0);
    first.extend(lookup("alice@test.local", 2));
    first.extend(lookup("nobody@test.local", 4));
    let exec = FakeExecutor::from_session(
        &session(16, "P52W1D"),
        vec![
            refused(3),
            directory(),
            fixture("principal_availability_response.json"),
        ],
    )
    .expecting(vec![
        first,
        listing(),
        // Bob is `d` and Alice herself is `c`; nobody has no call at all.
        vec![availability("d", start, end), availability("c", start, end)],
    ]);
    let (provider, exec) = over(exec);
    let report = provider
        .free_busy()
        .unwrap()
        .busy_times(&account(), &query(window, &asked))
        .await
        .unwrap();
    exec.all_expected_were_sent();
    assert_eq!(report.entries().len(), 3);
    // The report keeps the spelling that was asked.
    assert_eq!(report.entries()[0].address.as_str(), who(asked[0]).as_str());
    let PersonBusy::Answered {
        window: got,
        periods,
    } = &report.entries()[0].busy
    else {
        panic!("Bob should be answered: {:?}", report.entries()[0]);
    };
    assert_eq!(*got, window);
    let shape: Vec<_> = periods
        .iter()
        .map(|p| {
            (
                p.span.start().to_string(),
                p.span.end().to_string(),
                p.kind.clone(),
            )
        })
        .collect();
    assert_eq!(
        shape,
        [
            (
                "2026-04-01T09:00:00Z".to_owned(),
                "2026-04-01T10:30:00Z".to_owned(),
                BusyKind::Busy
            ),
            (
                "2026-04-01T11:00:00Z".to_owned(),
                "2026-04-01T12:00:00Z".to_owned(),
                BusyKind::Tentative
            ),
            (
                "2026-04-01T16:00:00Z".to_owned(),
                "2026-04-01T17:00:00Z".to_owned(),
                BusyKind::Busy
            ),
        ]
    );
    assert!(matches!(
        &report.entries()[1].busy,
        PersonBusy::Answered { periods, .. } if periods.len() == 1
    ));
    assert!(matches!(
        report.entries()[2].busy,
        PersonBusy::Unknown {
            reason: BusyUnknown::NotFound,
            ..
        }
    ));
}

#[tokio::test]
async fn a_principal_gone_between_the_listing_and_the_question_is_not_found() {
    let mut listing_doc = directory();
    let mut ghost = listing_doc["methodResponses"][0][1]["list"][2].clone();
    ghost["id"] = json!("zz");
    ghost["capabilities"]["urn:ietf:params:jmap:calendars"]["calendarAddress"] =
        json!("mailto:ghost@test.local");
    listing_doc["methodResponses"][0][1]["list"]
        .as_array_mut()
        .unwrap()
        .push(ghost);
    let (start, end) = ("2026-03-18T00:00:00Z", "2026-04-02T00:00:00Z");
    let asked = ["bob@test.local", "alice@test.local", "ghost@test.local"];
    let mut first = lookup(asked[0], 0);
    first.extend(lookup(asked[1], 2));
    first.extend(lookup(asked[2], 4));
    let exec = FakeExecutor::from_session(
        &session(16, "P52W1D"),
        vec![
            refused(3),
            listing_doc,
            fixture("principal_availability_response.json"),
        ],
    )
    .expecting(vec![
        first,
        listing(),
        vec![
            availability("d", start, end),
            availability("c", start, end),
            availability("zz", start, end),
        ],
    ]);
    let (provider, exec) = over(exec);
    let report = provider
        .free_busy()
        .unwrap()
        .busy_times(&account(), &query(range(start, end), &asked))
        .await
        .unwrap();
    exec.all_expected_were_sent();
    assert!(matches!(
        &report.entries()[2].busy,
        PersonBusy::Unknown { reason: BusyUnknown::NotFound, server_status: Some(status) }
            if status == "notFound"
    ));
}

#[tokio::test]
async fn a_server_that_takes_the_filter_answers_by_query_and_a_longer_address_is_not_the_person() {
    let bob = directory()["methodResponses"][0][1]["list"][2].clone();
    let mut longer = bob.clone();
    longer["id"] = json!("x");
    longer["capabilities"]["urn:ietf:params:jmap:calendars"]["calendarAddress"] =
        json!("mailto:abob@test.local");
    // The draft's shapes: a query answers ids, and the get reads them back.
    let found = json!({ "methodResponses": [
        ["Principal/query", { "ids": ["d"] }, "0"],
        ["Principal/get", { "list": [bob] }, "1"],
        ["Principal/query", { "ids": ["x"] }, "2"],
        ["Principal/get", { "list": [longer] }, "3"],
    ], "sessionState": "s" });
    let (start, end) = ("2026-04-01T00:00:00Z", "2026-04-02T00:00:00Z");
    let mut calls = lookup("bob@test.local", 0);
    calls.extend(lookup("carol@test.local", 2));
    let exec = FakeExecutor::from_session(
        &session(16, "P52W1D"),
        vec![found, fixture("principal_availability_response.json")],
    )
    .expecting(vec![calls, vec![availability("d", start, end)]]);
    let (provider, exec) = over(exec);
    let report = provider
        .free_busy()
        .unwrap()
        .busy_times(
            &account(),
            &query(range(start, end), &["bob@test.local", "carol@test.local"]),
        )
        .await
        .unwrap();
    exec.all_expected_were_sent();
    assert!(matches!(
        report.entries()[0].busy,
        PersonBusy::Answered { .. }
    ));
    assert!(matches!(
        report.entries()[1].busy,
        PersonBusy::Unknown {
            reason: BusyUnknown::NotFound,
            ..
        }
    ));
}

#[tokio::test]
async fn a_principal_the_account_may_not_ask_about_is_not_permitted_and_is_not_asked() {
    let mut doc = directory();
    doc["methodResponses"][0][1]["list"][2]["capabilities"]["urn:ietf:params:jmap:calendars"]["mayGetAvailability"] =
        json!(false);
    let exec = FakeExecutor::from_session(&session(16, "P52W1D"), vec![refused(1), doc])
        .expecting(vec![lookup("bob@test.local", 0), listing()]);
    let (provider, exec) = over(exec);
    let report = provider
        .free_busy()
        .unwrap()
        .busy_times(
            &account(),
            &query(
                range("2026-04-01T00:00:00Z", "2026-04-02T00:00:00Z"),
                &["bob@test.local"],
            ),
        )
        .await
        .unwrap();
    exec.all_expected_were_sent();
    assert!(matches!(
        report.entries()[0].busy,
        PersonBusy::Unknown {
            reason: BusyUnknown::NotPermitted,
            ..
        }
    ));
}

#[tokio::test]
async fn a_directory_the_server_will_not_list_leaves_everyone_unknown_with_its_error_type() {
    let forbidden = json!({ "methodResponses": [
        ["error", { "type": "forbidden", "description": "bob@test.local is a secret" }, "0"]
    ], "sessionState": "s" });
    let exec = FakeExecutor::from_session(&session(16, "P52W1D"), vec![refused(1), forbidden])
        .expecting(vec![lookup("bob@test.local", 0), listing()]);
    let (provider, _) = over(exec);
    let report = provider
        .free_busy()
        .unwrap()
        .busy_times(
            &account(),
            &query(
                range("2026-04-01T00:00:00Z", "2026-04-02T00:00:00Z"),
                &["bob@test.local"],
            ),
        )
        .await
        .unwrap();
    // The type is kept for the log; the server's own words are not.
    assert_eq!(
        report.entries()[0].busy,
        PersonBusy::Unknown {
            reason: BusyUnknown::NotPermitted,
            server_status: Some("forbidden".to_owned())
        }
    );
}
