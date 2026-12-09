use core::time::Duration;

use engine_core::{calendar::UtcRange, time::UtcDateTime};
use engine_provider::BusyUnknown;

use super::{MAX_PIECES, pieces, why};
use crate::{error::JmapError, request::CallId};

fn range(start: &str, end: &str) -> UtcRange {
    let at = |text| UtcDateTime::parse_rfc3339(text).unwrap();
    UtcRange::new(at(start), at(end)).unwrap()
}

const DAY: Duration = Duration::from_hours(24);

#[test]
fn a_range_within_the_limit_or_without_one_is_one_piece() {
    let asked = range("2026-04-01T00:00:00Z", "2026-04-03T00:00:00Z");
    assert_eq!(pieces(&asked, None), Some(vec![asked]));
    assert_eq!(pieces(&asked, Some(DAY * 2)), Some(vec![asked]));
    assert_eq!(pieces(&asked, Some(DAY * 30)), Some(vec![asked]));
}

#[test]
fn a_longer_range_is_consecutive_pieces_that_end_where_it_does() {
    let asked = range("2026-04-01T06:00:00Z", "2026-04-04T00:00:00Z");
    let cut = pieces(&asked, Some(DAY)).unwrap();
    assert_eq!(
        cut,
        [
            range("2026-04-01T06:00:00Z", "2026-04-02T06:00:00Z"),
            range("2026-04-02T06:00:00Z", "2026-04-03T06:00:00Z"),
            range("2026-04-03T06:00:00Z", "2026-04-04T00:00:00Z"),
        ]
    );
}

#[test]
fn a_range_that_needs_more_than_the_most_pieces_is_not_cut() {
    let eight = range("2026-04-01T00:00:00Z", "2026-04-09T00:00:00Z");
    assert_eq!(
        pieces(&eight, Some(DAY)).map(|cut| cut.len()),
        Some(MAX_PIECES)
    );
    let nine = range("2026-04-01T00:00:00Z", "2026-04-10T00:00:00Z");
    assert_eq!(pieces(&nine, Some(DAY)), None);
}

#[test]
fn a_method_error_is_a_reason_and_keeps_only_its_type() {
    let method = |error_type: &str| JmapError::method(CallId::from_wire("0"), error_type);
    let reason = |error_type: &str| why(&method(error_type));
    assert_eq!(
        reason("tooLarge"),
        (BusyUnknown::RangeTooLarge, Some("tooLarge".into()))
    );
    assert_eq!(
        reason("notFound"),
        (BusyUnknown::NotFound, Some("notFound".into()))
    );
    assert_eq!(
        reason("forbidden"),
        (BusyUnknown::NotPermitted, Some("forbidden".into()))
    );
    assert_eq!(
        reason("invalidArguments"),
        (BusyUnknown::NotAnswered, Some("invalidArguments".into()))
    );
    // A type that is not a code is not kept: it may say anything.
    assert_eq!(
        reason("bob@test.local was refused"),
        (BusyUnknown::NotAnswered, Some("other".into()))
    );
    assert_eq!(
        why(&JmapError::MissingResponse(CallId::from_wire("0"))),
        (BusyUnknown::NotAnswered, None)
    );
}
