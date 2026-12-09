//! Free/busy offline, the shaping of what is asked and answered: a range cut under the server's
//! limit, calls packed into requests, a status mapped, a failure kept to its person.

use std::sync::Arc;

use engine_core::calendar::{BusyKind, UtcRange};
use engine_provider::{BusyUnknown, FreeBusyReport, PersonBusy, Provider};
use serde_json::{Value, json};

use super::tests::{
    answer, availability, directory, listing, lookup, query, range, refused, reply, session,
};
use crate::provider::provider_test_support::{FakeExecutor, account, fixture, over};

type Requests = Vec<Vec<(&'static str, Value)>>;

/// Asks for Bob alone over `asked`: the lookup that is refused and the listing come first, then
/// `requests` are expected, answered by `answers`.
async fn bob(
    doc: Value,
    asked: UtcRange,
    requests: Requests,
    answers: Vec<Value>,
) -> (FreeBusyReport, Arc<FakeExecutor>) {
    let mut replies = vec![refused(1), directory()];
    replies.extend(answers);
    let mut expected: Requests = vec![lookup("bob@test.local", 0), listing()];
    expected.extend(requests);
    let (provider, exec) = over(FakeExecutor::from_session(&doc, replies).expecting(expected));
    let report = provider
        .free_busy()
        .unwrap()
        .busy_times(&account(), &query(asked, &["bob@test.local"]))
        .await
        .unwrap();
    exec.all_expected_were_sent();
    (report, exec)
}

fn spans(busy: &PersonBusy) -> Vec<(String, String, BusyKind)> {
    let PersonBusy::Answered { periods, .. } = busy else {
        panic!("expected an answer, got {busy:?}");
    };
    periods
        .iter()
        .map(|p| {
            (
                p.span.start().to_string(),
                p.span.end().to_string(),
                p.kind.clone(),
            )
        })
        .collect()
}

#[tokio::test]
async fn a_range_over_the_limit_is_asked_in_pieces_and_the_answers_are_stitched() {
    let asked = range("2026-04-01T00:00:00Z", "2026-04-03T12:00:00Z");
    let (report, _) = bob(
        session(16, "P1D"),
        asked,
        vec![vec![
            availability("d", "2026-04-01T00:00:00Z", "2026-04-02T00:00:00Z"),
            availability("d", "2026-04-02T00:00:00Z", "2026-04-03T00:00:00Z"),
            availability("d", "2026-04-03T00:00:00Z", "2026-04-03T12:00:00Z"),
        ]],
        vec![reply(vec![
            answer(&[("2026-04-01T22:00:00Z", "2026-04-02T00:00:00Z", "confirmed")]),
            answer(&[("2026-04-02T00:00:00Z", "2026-04-02T01:00:00Z", "confirmed")]),
            answer(&[("2026-04-03T10:00:00Z", "2026-04-03T11:00:00Z", "tentative")]),
        ])],
    )
    .await;
    // The window is the whole range: every piece answered. A period across a seam is one.
    assert!(matches!(
        &report.entries()[0].busy,
        PersonBusy::Answered { window, .. } if *window == asked
    ));
    assert_eq!(
        spans(&report.entries()[0].busy),
        [
            (
                "2026-04-01T22:00:00Z".into(),
                "2026-04-02T01:00:00Z".into(),
                BusyKind::Busy
            ),
            (
                "2026-04-03T10:00:00Z".into(),
                "2026-04-03T11:00:00Z".into(),
                BusyKind::Tentative
            ),
        ]
    );
}

#[tokio::test]
async fn one_piece_the_server_refuses_leaves_the_person_unknown_never_part_answered() {
    let too_large =
        fixture("principal_availability_too_large_response.json")["methodResponses"][0][1].clone();
    let (report, _) = bob(
        session(16, "P1D"),
        range("2026-04-01T00:00:00Z", "2026-04-03T00:00:00Z"),
        vec![vec![
            availability("d", "2026-04-01T00:00:00Z", "2026-04-02T00:00:00Z"),
            availability("d", "2026-04-02T00:00:00Z", "2026-04-03T00:00:00Z"),
        ]],
        vec![reply(vec![
            answer(&[("2026-04-01T09:00:00Z", "2026-04-01T10:00:00Z", "confirmed")]),
            too_large,
        ])],
    )
    .await;
    // The kept status is the error's type, not its description.
    assert_eq!(
        report.entries()[0].busy,
        PersonBusy::Unknown {
            reason: BusyUnknown::RangeTooLarge,
            server_status: Some("tooLarge".to_owned())
        }
    );
}

#[tokio::test]
async fn the_calls_fill_as_few_requests_as_the_session_allows() {
    let (_, exec) = bob(
        session(2, "P1D"),
        range("2026-04-01T00:00:00Z", "2026-04-04T00:00:00Z"),
        vec![
            vec![
                availability("d", "2026-04-01T00:00:00Z", "2026-04-02T00:00:00Z"),
                availability("d", "2026-04-02T00:00:00Z", "2026-04-03T00:00:00Z"),
            ],
            vec![availability(
                "d",
                "2026-04-03T00:00:00Z",
                "2026-04-04T00:00:00Z",
            )],
        ],
        vec![
            reply(vec![answer(&[]), answer(&[])]),
            reply(vec![answer(&[])]),
        ],
    )
    .await;
    assert_eq!(exec.request_count(), 4);
}

#[tokio::test]
async fn a_range_that_would_take_too_many_pieces_is_too_large_and_sends_nothing() {
    let (provider, exec) = over(FakeExecutor::from_session(&session(16, "P1D"), vec![]));
    let report = provider
        .free_busy()
        .unwrap()
        .busy_times(
            &account(),
            &query(
                range("2026-01-01T00:00:00Z", "2026-03-01T00:00:00Z"),
                &["bob@test.local"],
            ),
        )
        .await
        .unwrap();
    assert_eq!(exec.request_count(), 0);
    assert!(matches!(
        report.entries()[0].busy,
        PersonBusy::Unknown {
            reason: BusyUnknown::RangeTooLarge,
            server_status: None
        }
    ));
}

#[tokio::test]
async fn a_server_that_states_no_limit_is_asked_the_whole_range_at_once() {
    let mut doc = session(16, "P1D");
    doc["accounts"]["c"]["accountCapabilities"]["urn:ietf:params:jmap:principals:availability"] =
        json!({});
    let (report, _) = bob(
        doc,
        range("2026-01-01T00:00:00Z", "2028-01-01T00:00:00Z"),
        vec![vec![availability(
            "d",
            "2026-01-01T00:00:00Z",
            "2028-01-01T00:00:00Z",
        )]],
        vec![reply(vec![answer(&[])])],
    )
    .await;
    assert!(matches!(
        &report.entries()[0].busy,
        PersonBusy::Answered { periods, .. } if periods.is_empty()
    ));
}

#[tokio::test]
async fn every_status_is_a_kind_and_none_reads_as_free() {
    let (report, _) = bob(
        session(16, "P52W1D"),
        range("2026-04-01T00:00:00Z", "2026-04-02T00:00:00Z"),
        vec![vec![availability("d", "2026-04-01T00:00:00Z", "2026-04-02T00:00:00Z")]],
        vec![reply(vec![json!({ "list": [
            { "utcStart": "2026-04-01T01:00:00Z", "utcEnd": "2026-04-01T02:00:00Z", "busyStatus": "confirmed" },
            { "utcStart": "2026-04-01T03:00:00Z", "utcEnd": "2026-04-01T04:00:00Z", "busyStatus": "tentative" },
            { "utcStart": "2026-04-01T05:00:00Z", "utcEnd": "2026-04-01T06:00:00Z", "busyStatus": "unavailable" },
            { "utcStart": "2026-04-01T07:00:00Z", "utcEnd": "2026-04-01T08:00:00Z", "busyStatus": "something-new" },
            { "utcStart": "2026-04-01T09:00:00Z", "utcEnd": "2026-04-01T10:00:00Z" },
            { "utcStart": "2026-04-01T11:00:00Z", "utcEnd": "2026-04-01T11:00:00Z", "busyStatus": "confirmed" },
        ] })])],
    )
    .await;
    let kinds: Vec<BusyKind> = spans(&report.entries()[0].busy)
        .into_iter()
        .map(|(_, _, kind)| kind)
        .collect();
    // The empty period at 11:00 is dropped; the unknown status and the absent one are busy.
    assert_eq!(
        kinds,
        [
            BusyKind::Busy,
            BusyKind::Tentative,
            BusyKind::Unavailable,
            BusyKind::Busy,
            BusyKind::Busy
        ]
    );
}

#[tokio::test]
async fn a_period_that_cannot_be_read_leaves_the_person_unknown_not_free() {
    for bad in [
        json!({ "utcStart": "garbage", "utcEnd": "2026-04-01T02:00:00Z" }),
        json!({ "utcStart": "2026-04-01T03:00:00Z", "utcEnd": "2026-04-01T02:00:00Z" }),
        json!({ "utcEnd": "2026-04-01T02:00:00Z" }),
    ] {
        let (report, _) = bob(
            session(16, "P52W1D"),
            range("2026-04-01T00:00:00Z", "2026-04-02T00:00:00Z"),
            vec![vec![availability(
                "d",
                "2026-04-01T00:00:00Z",
                "2026-04-02T00:00:00Z",
            )]],
            vec![reply(vec![json!({ "list": [bad] })])],
        )
        .await;
        assert!(matches!(
            report.entries()[0].busy,
            PersonBusy::Unknown {
                reason: BusyUnknown::NotAnswered,
                server_status: None
            }
        ));
    }
}

#[tokio::test]
async fn a_call_the_server_refuses_or_leaves_out_is_that_person_alone() {
    let ask = || {
        vec![vec![
            availability("d", "2026-04-01T00:00:00Z", "2026-04-02T00:00:00Z"),
            availability("c", "2026-04-01T00:00:00Z", "2026-04-02T00:00:00Z"),
            availability("f", "2026-04-01T00:00:00Z", "2026-04-02T00:00:00Z"),
        ]]
    };
    let mut first = lookup("bob@test.local", 0);
    first.extend(lookup("alice@test.local", 2));
    first.extend(lookup("dave@test.local", 4));
    let mut expected: Requests = vec![first, listing()];
    expected.extend(ask());
    // Bob is refused, Alice answered, and Dave's call is missing from the answer.
    let answers = json!({ "methodResponses": [
        ["error", { "type": "forbidden", "description": "bob@test.local may not" }, "0"],
        ["Principal/getAvailability", answer(&[("2026-04-01T09:00:00Z", "2026-04-01T10:00:00Z", "confirmed")]), "1"],
    ], "sessionState": "s" });
    let (provider, exec) = over(
        FakeExecutor::from_session(
            &session(16, "P52W1D"),
            vec![refused(3), directory(), answers],
        )
        .expecting(expected),
    );
    let report = provider
        .free_busy()
        .unwrap()
        .busy_times(
            &account(),
            &query(
                range("2026-04-01T00:00:00Z", "2026-04-02T00:00:00Z"),
                &["bob@test.local", "alice@test.local", "dave@test.local"],
            ),
        )
        .await
        .unwrap();
    exec.all_expected_were_sent();
    assert_eq!(
        report.entries()[0].busy,
        PersonBusy::Unknown {
            reason: BusyUnknown::NotPermitted,
            server_status: Some("forbidden".to_owned())
        }
    );
    assert!(matches!(
        report.entries()[1].busy,
        PersonBusy::Answered { .. }
    ));
    assert_eq!(
        report.entries()[2].busy,
        PersonBusy::Unknown {
            reason: BusyUnknown::NotAnswered,
            server_status: None
        }
    );
}

#[tokio::test]
async fn a_request_that_fails_in_transit_fails_the_call() {
    // The replies stop after the listing: the availability request gets no answer.
    let (provider, _) = over(FakeExecutor::from_session(
        &session(16, "P52W1D"),
        vec![refused(1), directory()],
    ));
    assert!(
        provider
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
            .is_err()
    );
}
