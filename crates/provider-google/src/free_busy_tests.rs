//! Free/busy over `freeBusy`: the request that is sent, and what each answer makes of an address.
//! The fake serves its canned reply whatever the request says, so the request is read from the
//! log.

use engine_core::{calendar::UtcRange, ids::AccountId, time::UtcDateTime};
use engine_provider::{BusyUnknown, CalendarAddress, FreeBusyQuery, PersonBusy, Provider};
use serde_json::{Value, json};

use crate::{
    GoogleCalendarProvider,
    test_support::{FakeRoute, Request, json, recording_client},
};

const REPLY: &str = include_str!("../tests/fixtures/free_busy/free_busy.json");
const GROUP: &str = include_str!("../tests/fixtures/free_busy/free_busy_group.json");
const TOO_LONG: &str = include_str!("../tests/fixtures/free_busy/time_range_too_long.json");

fn at(text: &str) -> UtcDateTime {
    UtcDateTime::parse_rfc3339(text).unwrap()
}

fn address(text: &str) -> CalendarAddress {
    CalendarAddress::parse(text).unwrap()
}

fn query(from: &str, to: &str, addresses: &[&str]) -> FreeBusyQuery {
    FreeBusyQuery::new(
        UtcRange::new(at(from), at(to)).unwrap(),
        addresses.iter().map(|text| address(text)),
    )
    .unwrap()
}

fn two_days(addresses: &[&str]) -> FreeBusyQuery {
    query("2026-12-14T00:00:00Z", "2026-12-16T00:00:00Z", addresses)
}

fn provider(
    answer: FakeRoute,
) -> (
    GoogleCalendarProvider,
    std::sync::Arc<std::sync::Mutex<Vec<Request>>>,
) {
    let (client, log) = recording_client(vec![("POST /calendar/v3/freeBusy", answer)]);
    (GoogleCalendarProvider::new(client), log)
}

fn account() -> AccountId {
    AccountId::try_from("account-1").unwrap()
}

fn unknown(report: &engine_provider::FreeBusyReport, who: &str) -> (BusyUnknown, Option<String>) {
    match report.get(&address(who)).unwrap() {
        PersonBusy::Unknown {
            reason,
            server_status,
        } => (*reason, server_status.clone()),
        _ => panic!("{who} was answered"),
    }
}

#[tokio::test]
async fn the_request_names_the_calendars_and_the_range_in_utc() {
    let (provider, log) = provider(Ok(json(REPLY)));
    provider
        .free_busy()
        .expect("google can be asked")
        .busy_times(
            &account(),
            &two_days(&["Adele@example.com", "megan@example.com"]),
        )
        .await
        .unwrap();
    let log = log.lock().unwrap();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].method, "POST");
    assert_eq!(log[0].url, "https://google.test/calendar/v3/freeBusy");
    assert_eq!(
        log[0].body.as_ref().unwrap(),
        &json!({
            "timeMin": "2026-12-14T00:00:00Z",
            "timeMax": "2026-12-16T00:00:00Z",
            "items": [{ "id": "Adele@example.com" }, { "id": "megan@example.com" }],
        })
    );
}

#[tokio::test]
async fn busy_periods_are_read_merged_and_windowed_by_the_reply() {
    let (provider, _) = provider(Ok(json(REPLY)));
    let asked = two_days(&["adele@example.com", "megan@example.com"]);
    let report = provider
        .free_busy()
        .unwrap()
        .busy_times(&account(), &asked)
        .await
        .unwrap();
    let Some(PersonBusy::Answered { window, periods }) = report.get(&address("adele@example.com"))
    else {
        panic!("adele was answered");
    };
    assert_eq!(window, asked.range());
    // The two periods that touch are one; an offset is read as the instant it names.
    let spans: Vec<_> = periods
        .iter()
        .map(|p| (p.span.start().to_string(), p.span.end().to_string()))
        .collect();
    assert_eq!(
        spans,
        [
            (
                "2026-12-14T09:00:00Z".to_owned(),
                "2026-12-14T11:30:00Z".to_owned()
            ),
            (
                "2026-12-15T12:00:00Z".to_owned(),
                "2026-12-15T13:00:00Z".to_owned()
            ),
        ]
    );
    assert!(matches!(
        report.get(&address("megan@example.com")),
        Some(PersonBusy::Answered { periods, .. }) if periods.is_empty()
    ));
}

#[tokio::test]
async fn the_window_is_the_interval_google_says_it_queried_within_the_range_asked() {
    let mut reply = json(REPLY);
    reply["timeMin"] = json!("2026-12-14T12:00:00.000Z");
    let (provider, _) = self::provider(Ok(reply));
    let report = provider
        .free_busy()
        .unwrap()
        .busy_times(&account(), &two_days(&["megan@example.com"]))
        .await
        .unwrap();
    let Some(PersonBusy::Answered { window, .. }) = report.get(&address("megan@example.com"))
    else {
        panic!("megan was answered");
    };
    assert_eq!(window.start(), at("2026-12-14T12:00:00Z"));
    assert_eq!(window.end(), at("2026-12-16T00:00:00Z"));
}

#[tokio::test]
async fn an_error_beats_the_empty_busy_list_beside_it_and_an_absent_entry_is_unknown() {
    let (provider, _) = provider(Ok(json(REPLY)));
    let report = provider
        .free_busy()
        .unwrap()
        .busy_times(
            &account(),
            &two_days(&[
                "nobody@example.com",
                "big@example.com",
                "missing@example.com",
            ]),
        )
        .await
        .unwrap();
    assert_eq!(
        unknown(&report, "nobody@example.com"),
        (BusyUnknown::NotFound, Some("notFound".to_owned()))
    );
    assert_eq!(
        unknown(&report, "big@example.com"),
        (BusyUnknown::NotAnswered, Some("internalError".to_owned()))
    );
    assert_eq!(
        unknown(&report, "missing@example.com"),
        (BusyUnknown::NotAnswered, None)
    );
}

#[tokio::test]
async fn an_address_that_is_a_group_is_not_answered_for_its_members() {
    let (provider, _) = provider(Ok(json(GROUP)));
    let report = provider
        .free_busy()
        .unwrap()
        .busy_times(&account(), &two_days(&["team@example.com"]))
        .await
        .unwrap();
    assert_eq!(report.entries().len(), 1);
    assert_eq!(
        unknown(&report, "team@example.com"),
        (BusyUnknown::NotAnswered, None)
    );
}

#[tokio::test]
async fn fifty_calendars_make_a_call() {
    let people: Vec<String> = (0..120).map(|n| format!("person{n}@example.com")).collect();
    let people: Vec<&str> = people.iter().map(String::as_str).collect();
    // 100 is the most a query names.
    let (provider, log) = provider(Ok(json(REPLY)));
    let report = provider
        .free_busy()
        .unwrap()
        .busy_times(&account(), &two_days(&people[..100]))
        .await
        .unwrap();
    let sizes: Vec<usize> = log
        .lock()
        .unwrap()
        .iter()
        .map(|r| r.body.as_ref().unwrap()["items"].as_array().unwrap().len())
        .collect();
    assert_eq!(sizes, [50, 50]);
    assert_eq!(report.entries().len(), 100);
    assert!(report.entries().iter().all(|e| matches!(
        e.busy,
        PersonBusy::Unknown {
            reason: BusyUnknown::NotAnswered,
            ..
        }
    )));
}

#[tokio::test]
async fn a_range_google_refuses_is_range_too_large_for_everyone_not_an_error() {
    let (provider, _) = provider(Err((400, json(TOO_LONG))));
    let asked = query(
        "2026-01-01T00:00:00Z",
        "2030-01-01T00:00:00Z",
        &["adele@example.com"],
    );
    let report = provider
        .free_busy()
        .unwrap()
        .busy_times(&account(), &asked)
        .await
        .unwrap();
    assert_eq!(
        unknown(&report, "adele@example.com"),
        (
            BusyUnknown::RangeTooLarge,
            Some("timeRangeTooLong".to_owned())
        )
    );
}

#[tokio::test]
async fn any_other_failed_call_is_an_error() {
    let (provider, _) = provider(Err((
        403,
        json!({ "error": { "errors": [{ "reason": "rateLimitExceeded" }], "code": 403 } }),
    )));
    let result = provider
        .free_busy()
        .unwrap()
        .busy_times(&account(), &two_days(&["adele@example.com"]))
        .await;
    assert!(result.is_err());
}

#[test]
fn a_busy_entry_that_cannot_be_read_is_unknown() {
    let entry: Value = json!({ "busy": [{ "start": "2026-12-14T09:00:00Z" }] });
    assert_eq!(
        super::answer(&entry).unwrap_err().0,
        BusyUnknown::NotAnswered
    );
    assert_eq!(
        super::answer(&json!({})).unwrap_err().0,
        BusyUnknown::NotAnswered
    );
}

#[tokio::test]
async fn a_stated_interval_outside_the_range_asked_answers_nobody() {
    for (min, max) in [
        ("2027-01-01T00:00:00.000Z", "2027-01-02T00:00:00.000Z"),
        ("2026-12-16T00:00:00.000Z", "2026-12-14T00:00:00.000Z"),
    ] {
        let mut reply = json(REPLY);
        reply["timeMin"] = json!(min);
        reply["timeMax"] = json!(max);
        let (provider, _) = self::provider(Ok(reply));
        let report = provider
            .free_busy()
            .unwrap()
            .busy_times(&account(), &two_days(&["megan@example.com"]))
            .await
            .unwrap();
        assert_eq!(
            unknown(&report, "megan@example.com"),
            (BusyUnknown::NotAnswered, None),
            "{min} {max}"
        );
    }
}

#[tokio::test]
async fn an_interval_that_is_not_stated_or_cannot_be_read_is_the_range_asked() {
    for stated in [None, Some("not a time")] {
        let mut reply = json(REPLY);
        match stated {
            Some(text) => reply["timeMin"] = json!(text),
            None => {
                reply.as_object_mut().unwrap().remove("timeMin");
            }
        }
        let (provider, _) = self::provider(Ok(reply));
        let asked = two_days(&["megan@example.com"]);
        let report = provider
            .free_busy()
            .unwrap()
            .busy_times(&account(), &asked)
            .await
            .unwrap();
        assert!(matches!(
            report.get(&address("megan@example.com")),
            Some(PersonBusy::Answered { window, .. }) if window == asked.range()
        ));
    }
}
