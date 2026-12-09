//! Free/busy through the outbox, driven by what Stalwart, Nextcloud and SabreDAV answered
//! (`tests/fixtures/free-busy-*`), through the fake executor.

use std::sync::Arc;

use engine_core::{
    calendar::{BusyKind, UtcRange},
    error::FailureClass,
    ids::AccountId,
    time::UtcDateTime,
};
use engine_provider::{
    BusyUnknown, CalendarAddress, FreeBusyQuery, IgnoreConnectSteps, PersonBusy, Provider,
};

use super::*;
use crate::test_support::{Replay, ok, options, status};

const STALWART_PRINCIPAL: &str = include_str!("../tests/fixtures/principal-outbox-stalwart.xml");
const NEXTCLOUD_PRINCIPAL: &str = include_str!("../tests/fixtures/principal-outbox-nextcloud.xml");
const SABREDAV_PRINCIPAL: &str = include_str!("../tests/fixtures/principal-outbox-sabredav.xml");
const LENIENT_PRINCIPAL: &str = include_str!("../tests/fixtures/principal-addresses.xml");
const STALWART_ANSWER: &str = include_str!("../tests/fixtures/free-busy-stalwart.xml");
const NEXTCLOUD_ANSWER: &str = include_str!("../tests/fixtures/free-busy-nextcloud.xml");
const NEXTCLOUD_UNKNOWN: &str = include_str!("../tests/fixtures/free-busy-nextcloud-unknown.xml");
const NEXTCLOUD_DISABLED: &str = include_str!("../tests/fixtures/free-busy-nextcloud-disabled.xml");
const SABREDAV_501: &str = include_str!("../tests/fixtures/free-busy-sabredav-501.xml");
const AUTO: &str = "1, 3, calendar-access, calendar-auto-schedule";

/// The answer to the first `PROPFIND`, which names only the principal, as a server that does
/// not return the home from the start URL answers it.
fn root(principal: &str) -> String {
    format!(
        r#"<D:multistatus xmlns:D="DAV:"><D:response><D:href>/</D:href><D:propstat><D:prop><D:current-user-principal><D:href>{principal}</D:href></D:current-user-principal></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>"#
    )
}

async fn connect(replay: Arc<Replay>) -> CalDavProvider {
    CalDavProvider::with_executor(Box::new(replay), "/dav/cal", &IgnoreConnectSteps)
        .await
        .expect("discovery")
}

/// A Stalwart-shaped connect: the principal, then the principal's own answer, then `OPTIONS`.
async fn stalwart(post: &str, dav: Option<&str>) -> (CalDavProvider, Arc<Replay>) {
    let replay = Arc::new(Replay::new(vec![
        ok(&root("/dav/pal/alice%40test.local/")),
        ok(STALWART_PRINCIPAL),
        options(dav),
        status(200, post),
    ]));
    (connect(Arc::clone(&replay)).await, replay)
}

fn at(text: &str) -> UtcDateTime {
    text.parse().unwrap()
}

fn range(from: &str, to: &str) -> UtcRange {
    UtcRange::new(at(from), at(to)).unwrap()
}

fn who(address: &str) -> CalendarAddress {
    CalendarAddress::parse(address).unwrap()
}

fn query(from: &str, to: &str, addresses: &[&str]) -> FreeBusyQuery {
    FreeBusyQuery::new(range(from, to), addresses.iter().map(|a| who(a))).unwrap()
}

fn account() -> AccountId {
    AccountId::try_from("acct").unwrap()
}

async fn ask(provider: &CalDavProvider, query: &FreeBusyQuery) -> ProviderResult<FreeBusyReport> {
    provider
        .free_busy()
        .expect("the server can be asked")
        .busy_times(&account(), query)
        .await
}

fn answered(report: &FreeBusyReport, address: &str) -> (UtcRange, Vec<(String, BusyKind)>) {
    match report.get(&who(address)).expect("asked") {
        PersonBusy::Answered { window, periods } => (
            *window,
            periods
                .iter()
                .map(|p| (p.span.to_string(), p.kind.clone()))
                .collect(),
        ),
        other => panic!("{address}: {other:?}"),
    }
}

#[tokio::test]
async fn a_stalwart_answer_is_matched_by_recipient_whatever_order_the_server_wrote_it_in() {
    let (provider, replay) = stalwart(STALWART_ANSWER, Some(AUTO)).await;
    let asked = query(
        "2026-03-18T08:00:00Z",
        "2026-03-18T12:00:00Z",
        &[
            "bob@test.local",
            "nobody@test.local",
            "alice@test.local",
            "carol@test.local",
        ],
    );

    let report = ask(&provider, &asked).await.unwrap();

    let order: Vec<&str> = report
        .entries()
        .iter()
        .map(|entry| entry.address.as_str())
        .collect();
    assert_eq!(
        order,
        [
            "bob@test.local",
            "nobody@test.local",
            "alice@test.local",
            "carol@test.local"
        ],
        "the report keeps the order asked, not the order answered"
    );
    let (window, alice) = answered(&report, "alice@test.local");
    assert_eq!(window, *asked.range());
    assert_eq!(
        alice,
        [(
            "2026-03-18T09:00:00Z/2026-03-18T10:00:00Z".to_owned(),
            BusyKind::Busy
        )]
    );
    assert_eq!(answered(&report, "bob@test.local").1.len(), 0);
    assert_eq!(
        report.get(&who("nobody@test.local")),
        Some(&PersonBusy::Unknown {
            reason: BusyUnknown::NotFound,
            server_status: Some("3.7".to_owned()),
        })
    );

    // The request: one POST to the outbox, as the principal's own address, for whole UTC days.
    let writes = replay.writes();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].method, DavMethod::Post);
    assert!(writes[0].href.as_str().contains("/outbox/"));
    let body = &writes[0].body;
    assert!(
        body.contains("DTSTART:20260318T000000Z\r\nDTEND:20260319T000000Z\r\n"),
        "{body}"
    );
    assert!(
        body.contains("ORGANIZER:mailto:alice@test.local\r\n"),
        "{body}"
    );
    let attendees: Vec<&str> = body.lines().filter(|l| l.starts_with("ATTENDEE")).collect();
    assert_eq!(attendees.len(), 4);
    assert_eq!(attendees[0], "ATTENDEE:mailto:bob@test.local");
}

#[tokio::test]
async fn the_answer_is_clipped_back_to_the_range_asked() {
    let (provider, _) = stalwart(STALWART_ANSWER, Some(AUTO)).await;
    let asked = query(
        "2026-03-18T09:30:00Z",
        "2026-03-18T09:45:00Z",
        &["alice@test.local"],
    );

    let report = ask(&provider, &asked).await.unwrap();

    let (window, periods) = answered(&report, "alice@test.local");
    assert_eq!(window, *asked.range());
    assert_eq!(
        periods,
        [(
            "2026-03-18T09:30:00Z/2026-03-18T09:45:00Z".to_owned(),
            BusyKind::Busy
        )]
    );
}

#[tokio::test]
async fn nextcloud_busy_kinds_and_periods_outside_the_range_are_read_and_clipped() {
    let replay = Arc::new(Replay::new(vec![
        ok(&root("/remote.php/dav/principals/users/alice/")),
        ok(NEXTCLOUD_PRINCIPAL),
        options(Some(AUTO)),
        status(200, NEXTCLOUD_ANSWER),
    ]));
    let provider = connect(Arc::clone(&replay)).await;
    let asked = query(
        "2026-04-01T08:00:00Z",
        "2026-04-01T18:00:00Z",
        &["bob@test.local", "carol@test.local", "alice@test.local"],
    );

    let report = ask(&provider, &asked).await.unwrap();

    let (window, bob) = answered(&report, "bob@test.local");
    assert_eq!(
        window,
        *asked.range(),
        "the server covered the two days, the range is one"
    );
    assert_eq!(
        bob,
        [
            (
                "2026-04-01T09:00:00Z/2026-04-01T10:30:00Z".to_owned(),
                BusyKind::Busy
            ),
            (
                "2026-04-01T11:00:00Z/2026-04-01T12:00:00Z".to_owned(),
                BusyKind::Tentative
            ),
            (
                "2026-04-01T16:00:00Z/2026-04-01T17:00:00Z".to_owned(),
                BusyKind::Busy
            ),
        ],
        "the period on 2 April is outside the range"
    );
    assert_eq!(answered(&report, "alice@test.local").1.len(), 0);
    assert!(
        replay.writes()[0]
            .href
            .as_str()
            .ends_with("/remote.php/dav/calendars/alice/outbox/")
    );
}

#[tokio::test]
async fn a_window_that_does_not_start_at_utc_midnight_is_never_asked() {
    // NEXTCLOUD-NEW-1: Nextcloud answers such a window wrongly busy for a user with working
    // hours, so every request covers whole UTC days.
    for (from, to, start, end) in [
        (
            "2026-04-01T08:15:00Z",
            "2026-04-01T09:45:00Z",
            "20260401T000000Z",
            "20260402T000000Z",
        ),
        (
            "2026-04-01T00:00:00Z",
            "2026-04-02T00:00:00Z",
            "20260401T000000Z",
            "20260402T000000Z",
        ),
        (
            "2026-04-01T23:00:00Z",
            "2026-04-02T01:00:00Z",
            "20260401T000000Z",
            "20260403T000000Z",
        ),
    ] {
        let (provider, replay) = stalwart(STALWART_ANSWER, Some(AUTO)).await;
        let _ = ask(&provider, &query(from, to, &["alice@test.local"])).await;
        let body = replay.writes()[0].body.clone();
        assert!(
            body.contains(&format!("DTSTART:{start}\r\nDTEND:{end}\r\n")),
            "{from}..{to}: {body}"
        );
    }
}

#[tokio::test]
async fn nextcloud_answers_an_unknown_address_not_found() {
    let replay = Arc::new(Replay::new(vec![
        ok(&root("/remote.php/dav/principals/users/alice/")),
        ok(NEXTCLOUD_PRINCIPAL),
        options(Some(AUTO)),
        status(200, NEXTCLOUD_UNKNOWN),
    ]));
    let provider = connect(replay).await;
    let report = ask(
        &provider,
        &query(
            "2026-03-18T08:00:00Z",
            "2026-03-18T12:00:00Z",
            &["bob@test.local", "nobody@test.local"],
        ),
    )
    .await
    .unwrap();
    assert!(matches!(
        report.get(&who("nobody@test.local")),
        Some(PersonBusy::Unknown {
            reason: BusyUnknown::NotFound,
            ..
        })
    ));
    assert!(matches!(
        report.get(&who("bob@test.local")),
        Some(PersonBusy::Answered { .. })
    ));
}

#[tokio::test]
async fn a_forbidden_post_is_an_account_that_cannot_ask_not_a_person_unknown() {
    let replay = Arc::new(Replay::new(vec![
        ok(&root("/remote.php/dav/principals/users/alice/")),
        ok(NEXTCLOUD_PRINCIPAL),
        options(Some(AUTO)),
        status(403, NEXTCLOUD_DISABLED),
    ]));
    let provider = connect(replay).await;
    let error = ask(
        &provider,
        &query(
            "2026-04-01T08:00:00Z",
            "2026-04-01T18:00:00Z",
            &["bob@test.local"],
        ),
    )
    .await
    .unwrap_err();
    assert_eq!(error.class(), FailureClass::InvalidState);
}

#[path = "free_busy_refusal_tests.rs"]
mod refusals;
