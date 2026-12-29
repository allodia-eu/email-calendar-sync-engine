//! Storing an event's new version over the copy an import made: the answers Stalwart, SabreDAV and
//! Nextcloud gave to the same `PUT` with `If-Match` (Stalwart's `412` has no body).

use engine_core::{
    error::FailureClass,
    ids::EventId,
    version::{ETag, RevisionTokens},
};
use engine_provider::{
    ProviderResult, TargetRefusal,
    import::{CalendarImporter, EventReplacement, ReplaceOutcome},
};

use super::tests::{EVENT, PROPS, account, event, ours, target, target_advertising};
use crate::{
    response::HttpResponse,
    test_support::{Replay, ok, status, wrote},
    transport::{DavMethod, Precondition},
};

const SABRE_STALE: &str = include_str!("../tests/fixtures/import/sabredav-replace-stale.xml");
const SABRE_GONE: &str = include_str!("../tests/fixtures/import/sabredav-replace-gone.xml");
const NEXTCLOUD_STALE: &str = include_str!("../tests/fixtures/import/nextcloud-replace-stale.xml");
const NEXTCLOUD_GONE: &str = include_str!("../tests/fixtures/import/nextcloud-replace-gone.xml");
const THROTTLED: &str = include_str!("../tests/fixtures/concurrency-limit-stalwart.json");

fn seen() -> RevisionTokens {
    RevisionTokens::from_etag(ETag::new("\"3301846754\""))
}

fn copy_of(text: &str) -> EventReplacement {
    EventReplacement::new(event(text), ours(), seen())
}

/// The copy as an import stored it.
fn copy() -> HttpResponse {
    let marked = engine_ical::import_object(EVENT).expect("one event");
    status(200, marked.ical.as_str())
}

/// `first`, then the `404` to every spelling a missing member is asked for in (`crate::keyed`).
fn then_missing(mut first: Vec<HttpResponse>) -> Vec<HttpResponse> {
    first.resize_with(first.len() + 5, || status(404, ""));
    first
}

/// Replaces the copy with a renamed event, answered by `after`.
async fn replace(
    after: Vec<HttpResponse>,
) -> (ProviderResult<ReplaceOutcome>, std::sync::Arc<Replay>) {
    let mut answers = vec![ok(PROPS)];
    answers.extend(after);
    let (provider, replay) = target(answers).await;
    let new = copy_of(&EVENT.replace("SUMMARY:Captured", "SUMMARY:Moved"));
    let mut answers = provider.replace_events(&account(), &[new]).await;
    assert_eq!(answers.len(), 1);
    (answers.remove(0), replay)
}

#[tokio::test]
async fn a_replacement_goes_over_the_version_last_seen_telling_nobody() {
    let (answer, replay) = replace(vec![copy(), wrote(204, Some("\"3182410974\""))]).await;

    assert_eq!(
        answer.expect("answered"),
        ReplaceOutcome::Replaced(RevisionTokens::from_etag(ETag::new("\"3182410974\"")))
    );
    let writes = replay.writes();
    assert_eq!(writes.len(), 1);
    let put = &writes[0];
    assert_eq!(
        (put.method, put.href.as_str()),
        (DavMethod::Put, ours().as_str())
    );
    assert_eq!(
        put.precondition,
        Precondition::IfMatch("\"3301846754\"".to_owned())
    );
    assert_eq!(put.content_type, Some("text/calendar; charset=utf-8"));
    assert!(put.body.contains("SUMMARY:Moved"));
    let parties: Vec<&str> = put
        .body
        .lines()
        .filter(|line| line.starts_with("ORGANIZER") || line.starts_with("ATTENDEE"))
        .collect();
    assert_eq!(parties.len(), 2);
    assert!(
        parties
            .iter()
            .all(|line| line.contains(";SCHEDULE-AGENT=CLIENT:mailto:")),
        "{parties:?}"
    );
}

/// Stalwart answers a `PUT` of the bytes it holds without an `ETag`.
#[tokio::test]
async fn a_stored_replacement_without_an_etag_says_it_must_be_read() {
    let (answer, _) = replace(vec![copy(), wrote(204, None)]).await;
    assert_eq!(
        answer.expect("answered"),
        ReplaceOutcome::Replaced(RevisionTokens::none())
    );
}

/// One `412` for both, so the address is asked which it is.
#[tokio::test]
async fn a_copy_that_changed_and_one_that_is_gone_are_told_apart() {
    for body in ["", SABRE_STALE, NEXTCLOUD_STALE] {
        let (answer, replay) = replace(vec![copy(), status(412, body), ok("")]).await;
        assert_eq!(answer.expect("answered"), ReplaceOutcome::Changed);
        assert_eq!(replay.writes().len(), 1);
    }
    for body in ["", SABRE_GONE, NEXTCLOUD_GONE] {
        let (answer, replay) = replace(then_missing(vec![copy(), status(412, body)])).await;
        assert_eq!(answer.expect("answered"), ReplaceOutcome::Gone);
        assert_eq!(replay.writes().len(), 1);
    }
    let (answer, _) = replace(then_missing(vec![copy()])).await;
    assert_eq!(answer.expect("answered"), ReplaceOutcome::Gone);
}

#[tokio::test]
async fn a_copy_already_gone_is_not_written() {
    let (answer, replay) = replace(then_missing(Vec::new())).await;
    assert_eq!(answer.expect("answered"), ReplaceOutcome::Gone);
    assert!(replay.writes().is_empty());
}

/// Stalwart sent the attendee a `CANCEL` for exactly this write (`tests/scheduling/import.rs`).
#[tokio::test]
async fn a_copy_whose_parties_the_server_tells_is_not_written_over() {
    let half = EVENT.replace("ORGANIZER:", "ORGANIZER;SCHEDULE-AGENT=CLIENT:");
    for scheduled in [EVENT, half.as_str(), "not a calendar"] {
        let (answer, replay) = replace(vec![status(200, scheduled)]).await;
        assert_eq!(answer.expect("answered"), ReplaceOutcome::WouldNotify);
        assert!(replay.writes().is_empty());
    }
}

/// SabreDAV and Nextcloud store another `UID` over the copy without complaint, so the pairing is
/// checked where the copy is read. A `UID` with its comma escaped, as Stalwart stores it, is the
/// same one.
#[tokio::test]
async fn an_event_paired_with_the_copy_of_another_is_not_written() {
    let other = copy().body.replace("capture-1@", "capture-2@");
    let (answer, replay) = replace(vec![status(200, &other)]).await;
    let refused = answer.unwrap_err();
    assert_eq!(refused.class(), FailureClass::Conflict);
    assert!(!refused.requires_confirmation());
    assert!(replay.writes().is_empty());

    let comma = EVENT.replace("capture-1@", "a,b@");
    let marked = engine_ical::import_object(&comma).expect("one event");
    let held = marked.ical.as_str().replace("a,b@", "a\\,b@");
    let (provider, _) = target(vec![ok(PROPS), status(200, &held), wrote(204, None)]).await;
    let answers = provider
        .replace_events(&account(), &[copy_of(&comma)])
        .await;
    assert!(matches!(answers[0], Ok(ReplaceOutcome::Replaced(_))));
}

#[tokio::test]
async fn a_server_that_schedules_nothing_is_not_asked_for_the_copy() {
    let (provider, replay) =
        target_advertising("1, 3, calendar-access", vec![ok(PROPS), wrote(204, None)]).await;
    let answers = provider.replace_events(&account(), &[copy_of(EVENT)]).await;
    assert!(matches!(answers[0], Ok(ReplaceOutcome::Replaced(_))));
    assert!(
        replay
            .seen()
            .iter()
            .all(|(verb, _)| *verb != DavMethod::Get)
    );
}

#[tokio::test]
async fn a_lost_answer_may_have_been_stored_and_is_not_sent_again() {
    let (answer, replay) = replace(vec![copy(), status(502, "")]).await;
    assert!(answer.unwrap_err().requires_confirmation());
    assert_eq!(replay.writes().len(), 1);
}

#[tokio::test]
async fn a_replacement_that_cannot_be_sent_or_is_refused_writes_nothing() {
    // The copy, or the address after a `412`, that cannot be read.
    for after in [
        vec![status(503, "")],
        vec![copy(), status(412, ""), status(503, "")],
    ] {
        let failed = replace(after).await.0.unwrap_err();
        assert_eq!(failed.class(), FailureClass::Retryable);
        assert!(!failed.requires_confirmation());
    }
    // Stalwart answers a missing calendar `409`.
    let (answer, _) = replace(vec![copy(), status(409, "")]).await;
    assert_eq!(
        answer.unwrap_err().target_refusal(),
        Some(TargetRefusal::NoSuchContainer)
    );
    // Its `412` for an invalid object is not a changed copy (STALWART-2).
    let invalid = super::tests::STALWART_INVALID;
    let (answer, _) = replace(vec![copy(), status(412, invalid)]).await;
    assert!(answer.unwrap_err().is_item_unavailable());

    let (provider, replay) = target(vec![ok(PROPS), copy()]).await;
    let task = EVENT.replace("VEVENT", "VTODO");
    let unguarded = EventReplacement::new(event(EVENT), ours(), RevisionTokens::none());
    let collection = EventId::try_from("https://elsewhere.example/a/").unwrap();
    let answers = provider
        .replace_events(
            &account(),
            &[
                copy_of(&task),
                unguarded,
                EventReplacement::new(event(EVENT), collection, seen()),
            ],
        )
        .await;
    assert!(answers[0].as_ref().unwrap_err().is_item_unavailable());
    assert!(answers[1..].iter().all(Result::is_err));
    assert!(replay.writes().is_empty());
}

#[tokio::test]
async fn a_throttle_ends_the_batch() {
    let (provider, replay) = target(vec![ok(PROPS), copy(), status(400, THROTTLED)]).await;
    let batch = [copy_of(EVENT), copy_of(EVENT)];
    let answers = provider.replace_events(&account(), &batch).await;
    assert_eq!(answers.len(), 2);
    for answer in &answers {
        assert_eq!(
            answer.as_ref().unwrap_err().class(),
            FailureClass::RateLimited
        );
    }
    assert_eq!(replay.writes().len(), 1, "the second is not sent");
}
