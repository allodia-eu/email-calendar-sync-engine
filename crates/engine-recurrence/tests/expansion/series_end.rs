//! When a series' last occurrence ends ([`series_end`]): the end a caller gives a meeting made for
//! a series, so that it outlives every occurrence.

use engine_core::{
    calendar::{Recurrence, RecurrenceOverride},
    patch::PatchObject,
    time::{CalendarDate, Duration},
};
use engine_recurrence::series_end;
use serde_json::json;

use super::*;

fn hour() -> Duration {
    "PT1H".parse().expect("valid duration")
}

fn end_of(start: &CalendarDateTime, recurrence: Option<&Recurrence>) -> Option<String> {
    series_end(start, hour(), recurrence, &host())
        .expect("the series is understood")
        .map(|end| end.to_string())
}

fn weekly(bound: RecurrenceBound) -> Recurrence {
    let mut recurrence = Recurrence::from_rule(rule(Frequency::Weekly));
    recurrence.rules[0].bound = bound;
    recurrence
}

#[test]
fn an_event_that_does_not_recur_ends_at_its_own_end() {
    let start = zoned("2026-06-02T09:00:00", "Europe/Amsterdam");
    assert_eq!(
        end_of(&start, None).as_deref(),
        Some("2026-06-02T08:00:00Z")
    );
    let empty = Recurrence::default();
    assert_eq!(
        end_of(&start, Some(&empty)).as_deref(),
        Some("2026-06-02T08:00:00Z")
    );
}

#[test]
fn a_series_that_recurs_forever_has_no_end() {
    let start = utc("2026-06-02T09:00:00");
    assert_eq!(
        end_of(&start, Some(&weekly(RecurrenceBound::Unbounded))),
        None
    );
    // One unbounded rule among bounded ones still recurs forever.
    let mut both = weekly(count(3));
    both.rules.push(rule(Frequency::Daily));
    assert_eq!(end_of(&start, Some(&both)), None);
}

#[test]
fn a_counted_series_ends_with_its_last_occurrence_in_its_own_zone() {
    // Weekly from 2026-10-13, ten times: the last on 2026-12-15, after the clocks went back, so
    // 09:00 in Amsterdam is 08:00 UTC and the hour ends at 09:00 UTC.
    let start = zoned("2026-10-13T09:00:00", "Europe/Amsterdam");
    assert_eq!(
        end_of(&start, Some(&weekly(count(10)))).as_deref(),
        Some("2026-12-15T09:00:00Z")
    );
}

#[test]
fn a_series_until_a_time_ends_with_the_last_occurrence_at_or_before_it() {
    let start = utc("2026-06-02T09:00:00");
    // The 30th at 08:00 is before that day's 09:00 occurrence, so the 23rd is the last.
    let until = weekly(RecurrenceBound::Until(ldt("2026-06-30T08:00:00")));
    assert_eq!(
        end_of(&start, Some(&until)).as_deref(),
        Some("2026-06-23T10:00:00Z")
    );
}

#[test]
fn a_counted_series_years_long_is_found_without_a_window() {
    let start = utc("2026-06-02T09:00:00");
    let mut yearly = Recurrence::from_rule(rule(Frequency::Yearly));
    yearly.rules[0].bound = count(50);
    assert_eq!(
        end_of(&start, Some(&yearly)).as_deref(),
        Some("2075-06-02T10:00:00Z")
    );
}

#[test]
fn an_excluded_or_cancelled_last_occurrence_is_not_the_last() {
    let start = utc("2026-06-02T09:00:00");
    let mut excluded = weekly(count(3));
    excluded
        .overrides
        .insert(ldt("2026-06-16T09:00:00"), RecurrenceOverride::Excluded);
    assert_eq!(
        end_of(&start, Some(&excluded)).as_deref(),
        Some("2026-06-09T10:00:00Z")
    );
    let mut cancelled = weekly(count(3));
    cancelled.overrides.insert(
        ldt("2026-06-16T09:00:00"),
        RecurrenceOverride::Patch(
            PatchObject::new([("status".to_owned(), json!("cancelled"))]).unwrap(),
        ),
    );
    assert_eq!(
        end_of(&start, Some(&cancelled)).as_deref(),
        Some("2026-06-09T10:00:00Z")
    );
}

#[test]
fn an_occurrence_moved_or_added_past_the_rule_ends_the_series() {
    let start = utc("2026-06-02T09:00:00");
    let mut moved = weekly(count(2));
    moved.overrides.insert(
        ldt("2026-06-09T09:00:00"),
        RecurrenceOverride::Patch(
            PatchObject::new([
                ("start".to_owned(), json!("2026-07-20T14:00:00")),
                ("duration".to_owned(), json!("PT2H")),
            ])
            .unwrap(),
        ),
    );
    assert_eq!(
        end_of(&start, Some(&moved)).as_deref(),
        Some("2026-07-20T16:00:00Z")
    );
    let mut added = weekly(count(2));
    added.overrides.insert(
        ldt("2026-09-01T09:00:00"),
        RecurrenceOverride::Patch(PatchObject::new([]).unwrap()),
    );
    assert_eq!(
        end_of(&start, Some(&added)).as_deref(),
        Some("2026-09-01T10:00:00Z")
    );
}

#[test]
fn a_series_whose_every_occurrence_is_excluded_ends_at_its_own_end() {
    let start = utc("2026-06-02T09:00:00");
    let mut none_left = weekly(count(1));
    none_left
        .overrides
        .insert(ldt("2026-06-02T09:00:00"), RecurrenceOverride::Excluded);
    assert_eq!(
        end_of(&start, Some(&none_left)).as_deref(),
        Some("2026-06-02T10:00:00Z")
    );
}

#[test]
fn a_floating_series_resolves_through_the_host_zone_and_an_all_day_one_at_midnight() {
    let floating = CalendarDateTime::Floating(ldt("2026-06-02T09:00:00"));
    let amsterdam = TimeZoneId::iana("Europe/Amsterdam").unwrap();
    assert_eq!(
        series_end(&floating, hour(), Some(&weekly(count(2))), &amsterdam)
            .unwrap()
            .map(|end| end.to_string())
            .as_deref(),
        Some("2026-06-09T08:00:00Z")
    );
    let all_day = CalendarDateTime::Date(CalendarDate::new(2026, 6, 2).unwrap());
    let day: Duration = "P1D".parse().unwrap();
    assert_eq!(
        series_end(&all_day, day, Some(&weekly(count(2))), &host())
            .unwrap()
            .map(|end| end.to_string())
            .as_deref(),
        Some("2026-06-10T00:00:00Z")
    );
}
