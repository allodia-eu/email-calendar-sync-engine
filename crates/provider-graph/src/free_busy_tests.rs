//! Free/busy over `getSchedule`: the request that is sent, and what each answer makes of an
//! address. The fake serves its canned reply whatever the request says, so the request is read
//! from the log.

use engine_core::{
    calendar::{BusyKind, UtcRange},
    error::FailureClass,
    ids::AccountId,
    time::UtcDateTime,
};
use engine_provider::{
    BusyUnknown, CalendarAddress, FreeBusyQuery, PersonBusy, Provider, ProviderError,
};
use serde_json::{Value, json};

use crate::{
    GraphProvider,
    principal::{MailboxAddress, MailboxPrincipal},
    test_support::{FakeRoute, PreferLog, RequestLog, fake_client_logged, json},
};

const SCHEDULE: &str = include_str!("../tests/fixtures/free_busy/get_schedule.json");
const ERRORS: &str = include_str!("../tests/fixtures/free_busy/get_schedule_errors.json");
const ORGANIZATION: &str = include_str!("../tests/fixtures/organization/organization.json");
const MSA_REFUSAL: &str = include_str!("../tests/fixtures/error/organization_msa_unsupported.json");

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

fn day(addresses: &[&str]) -> FreeBusyQuery {
    query("2026-12-14T00:00:00Z", "2026-12-15T00:00:00Z", addresses)
}

fn provider(routes: Vec<(&str, FakeRoute)>) -> (GraphProvider, PreferLog, RequestLog) {
    let (client, prefers, requests) = fake_client_logged(routes);
    let provider = GraphProvider::new(client, "folder-inbox".try_into().unwrap());
    (provider, prefers, requests)
}

fn work(reply: &str) -> Vec<(&'static str, FakeRoute)> {
    vec![
        ("/organization", Ok(json(ORGANIZATION))),
        ("/calendar/getSchedule", Ok(json(reply))),
    ]
}

fn account() -> AccountId {
    AccountId::try_from("account-1").unwrap()
}

/// The bodies of the `getSchedule` requests, in order.
fn bodies(requests: &RequestLog) -> Vec<Value> {
    requests
        .lock()
        .unwrap()
        .iter()
        .filter(|(method, url, _)| *method == "POST" && url.ends_with("/calendar/getSchedule"))
        .map(|(_, _, body)| body.clone().expect("a body"))
        .collect()
}

#[tokio::test]
async fn the_request_names_the_addresses_and_the_range_in_utc() {
    let (provider, prefers, requests) = provider(work(SCHEDULE));
    let free_busy = provider.free_busy().expect("graph can be asked");
    free_busy
        .busy_times(
            &account(),
            &day(&["Adele@example.com", "megan@example.com"]),
        )
        .await
        .unwrap();

    let requests = requests.lock().unwrap();
    let post = requests.iter().find(|r| r.0 == "POST").unwrap();
    assert_eq!(post.1, "https://graph.test/me/calendar/getSchedule");
    assert_eq!(
        post.2.as_ref().unwrap(),
        &json!({
            "schedules": ["Adele@example.com", "megan@example.com"],
            "startTime": { "dateTime": "2026-12-14T00:00:00", "timeZone": "UTC" },
            "endTime": { "dateTime": "2026-12-15T00:00:00", "timeZone": "UTC" },
        })
    );
    let prefers = prefers.lock().unwrap();
    assert_eq!(
        prefers.as_slice(),
        [(
            "https://graph.test/me/calendar/getSchedule".to_owned(),
            Some("outlook.timezone=\"UTC\"".to_owned())
        )]
    );
}

#[tokio::test]
async fn a_shared_mailbox_is_asked_through_its_own_root() {
    let (client, _, requests) = fake_client_logged(work(SCHEDULE));
    let principal = MailboxPrincipal::User(MailboxAddress::new("team@example.com").unwrap());
    let provider = GraphProvider::new(
        client.with_principal(principal),
        "folder-inbox".try_into().unwrap(),
    );
    provider
        .free_busy()
        .unwrap()
        .busy_times(&account(), &day(&["adele@example.com"]))
        .await
        .unwrap();
    let requests = requests.lock().unwrap();
    let post = requests.iter().find(|r| r.0 == "POST").unwrap();
    assert_eq!(
        post.1,
        "https://graph.test/users/team@example.com/calendar/getSchedule"
    );
}

#[tokio::test]
async fn items_are_read_by_status_and_free_ones_are_dropped() {
    let (provider, ..) = provider(work(SCHEDULE));
    let asked = day(&["adele@example.com", "megan@example.com"]);
    let report = provider
        .free_busy()
        .unwrap()
        .busy_times(&account(), &asked)
        .await
        .unwrap();
    let PersonBusy::Answered { window, periods } =
        report.get(&address("adele@example.com")).unwrap()
    else {
        panic!("adele was answered");
    };
    assert_eq!(window, asked.range());
    let kinds: Vec<_> = periods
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
        kinds,
        [
            (
                "2026-12-14T11:00:00Z",
                "2026-12-14T12:00:00Z",
                BusyKind::WorkingElsewhere
            ),
            (
                "2026-12-14T12:00:00Z",
                "2026-12-14T14:00:00Z",
                BusyKind::Busy
            ),
            (
                "2026-12-14T15:00:00Z",
                "2026-12-14T16:00:00Z",
                BusyKind::Tentative
            ),
            (
                "2026-12-14T16:00:00Z",
                "2026-12-14T17:00:00Z",
                BusyKind::OutOfOffice
            ),
        ]
        .map(|(s, e, k)| (s.to_owned(), e.to_owned(), k))
    );
}

#[tokio::test]
async fn an_address_is_matched_by_its_id_not_its_place() {
    // The reply lists megan first and spells adele differently; neither moves.
    let mut reply = json(SCHEDULE);
    reply["value"].as_array_mut().unwrap().reverse();
    reply["value"][1]["scheduleId"] = json!("ADELE@Example.com");
    let (provider, ..) = self::provider(vec![
        ("/organization", Ok(json(ORGANIZATION))),
        ("/calendar/getSchedule", Ok(reply)),
    ]);
    let report = provider
        .free_busy()
        .unwrap()
        .busy_times(
            &account(),
            &day(&["adele@example.com", "megan@example.com"]),
        )
        .await
        .unwrap();
    let busy = |who: &str| match report.get(&address(who)).unwrap() {
        PersonBusy::Answered { periods, .. } => periods.len(),
        _ => panic!("{who} was answered"),
    };
    assert_eq!(
        (busy("adele@example.com"), busy("megan@example.com")),
        (4, 1)
    );
}

#[tokio::test]
async fn an_address_the_reply_leaves_out_is_unknown_never_free() {
    let (provider, ..) = provider(work(SCHEDULE));
    let report = provider
        .free_busy()
        .unwrap()
        .busy_times(
            &account(),
            &day(&["adele@example.com", "missing@example.com"]),
        )
        .await
        .unwrap();
    assert_eq!(report.entries().len(), 2);
    assert_eq!(
        report.get(&address("missing@example.com")),
        Some(&PersonBusy::Unknown {
            reason: BusyUnknown::NotAnswered,
            server_status: None
        })
    );
}

#[tokio::test]
async fn each_error_is_read_as_a_reason_and_only_its_code_is_kept() {
    let (provider, ..) = provider(work(ERRORS));
    let report = provider
        .free_busy()
        .unwrap()
        .busy_times(
            &account(),
            &day(&[
                "nobody@example.com",
                "nodirectory@example.com",
                "elsewhere@example.net",
                "private@example.com",
                "busy-all-year@example.com",
                "odd@example.com",
            ]),
        )
        .await
        .unwrap();
    let reasons: Vec<_> = report
        .entries()
        .iter()
        .map(|entry| match &entry.busy {
            PersonBusy::Unknown {
                reason,
                server_status,
            } => (*reason, server_status.clone()),
            _ => panic!("an error read as an answer"),
        })
        .collect();
    assert_eq!(
        reasons,
        [
            (
                BusyUnknown::NotFound,
                Some("ErrorMailRecipientNotFound".to_owned())
            ),
            (BusyUnknown::NotFound, Some("5009".to_owned())),
            (BusyUnknown::NotAnswered, Some("5016".to_owned())),
            (
                BusyUnknown::NotPermitted,
                Some("ErrorAccessDenied".to_owned())
            ),
            (BusyUnknown::RangeTooLarge, Some("5006".to_owned())),
            (
                BusyUnknown::NotAnswered,
                Some("ErrorInternalServerError".to_owned())
            ),
        ]
    );
}

#[tokio::test]
async fn twenty_addresses_make_a_call_and_a_long_range_is_asked_in_pieces() {
    let people: Vec<String> = (0..25).map(|n| format!("person{n}@example.com")).collect();
    let people: Vec<&str> = people.iter().map(String::as_str).collect();
    let (provider, _, requests) = provider(work(SCHEDULE));
    // 70 days: two pieces of at most 61 days.
    let asked = query("2026-12-01T00:00:00Z", "2027-02-09T00:00:00Z", &people);
    let report = provider
        .free_busy()
        .unwrap()
        .busy_times(&account(), &asked)
        .await
        .unwrap();
    let sent = bodies(&requests);
    let shape: Vec<_> = sent
        .iter()
        .map(|body| {
            (
                body["schedules"].as_array().unwrap().len(),
                body["startTime"]["dateTime"].as_str().unwrap().to_owned(),
                body["endTime"]["dateTime"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    let (first_end, second_end) = ("2027-01-31T00:00:00", "2027-02-09T00:00:00");
    assert_eq!(
        shape,
        [
            (20, "2026-12-01T00:00:00".to_owned(), first_end.to_owned()),
            (20, first_end.to_owned(), second_end.to_owned()),
            (5, "2026-12-01T00:00:00".to_owned(), first_end.to_owned()),
            (5, first_end.to_owned(), second_end.to_owned()),
        ]
    );
    // None of them is in the canned reply: all 25 are there, unknown.
    assert_eq!(report.entries().len(), 25);
}

#[tokio::test]
async fn a_range_too_long_to_piece_is_refused_without_asking() {
    let (provider, _, requests) = provider(work(SCHEDULE));
    let asked = query(
        "2026-01-01T00:00:00Z",
        "2028-01-01T00:00:00Z",
        &["adele@example.com"],
    );
    let report = provider
        .free_busy()
        .unwrap()
        .busy_times(&account(), &asked)
        .await
        .unwrap();
    assert!(matches!(
        report.get(&address("adele@example.com")),
        Some(PersonBusy::Unknown {
            reason: BusyUnknown::RangeTooLarge,
            ..
        })
    ));
    assert_eq!(bodies(&requests).len(), 0);
}

#[tokio::test]
async fn a_personal_account_fails_as_invalid_state_and_is_asked_once() {
    let (provider, _, requests) = provider(vec![
        ("/organization", Err((400, json(MSA_REFUSAL)))),
        ("/calendar/getSchedule", Ok(json(SCHEDULE))),
    ]);
    for _ in 0..2 {
        let error: ProviderError = provider
            .free_busy()
            .expect("the accessor is not conditional")
            .busy_times(&account(), &day(&["adele@example.com"]))
            .await
            .unwrap_err();
        assert_eq!(error.class(), FailureClass::InvalidState);
    }
    let requests = requests.lock().unwrap();
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.1.contains("/organization"))
            .count(),
        1
    );
    assert!(requests.iter().all(|r| r.0 == "GET"), "nothing was posted");
}

#[tokio::test]
async fn a_failed_call_is_an_error_not_a_report() {
    let (provider, ..) = provider(vec![
        ("/organization", Ok(json(ORGANIZATION))),
        (
            "/calendar/getSchedule",
            Err((
                403,
                json!({ "error": { "code": "ErrorAccessDenied", "message": "" } }),
            )),
        ),
    ]);
    let result = provider
        .free_busy()
        .unwrap()
        .busy_times(&account(), &day(&["adele@example.com"]))
        .await;
    assert!(result.is_err());
}
