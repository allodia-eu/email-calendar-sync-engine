//! Series the writer meets at the edges: every form of start, an occurrence that changes
//! nothing, a called-off series, a start a clock change swallows or repeats, and a series that
//! outlasts what a `VTIMEZONE` is checked for.

use std::num::NonZeroU32;

use engine_core::{
    calendar::{
        EventStatus, Frequency, OverrideBuilder, Recurrence, RecurrenceBound, RecurrenceOverride,
        RecurrenceRule,
    },
    time::{CalendarDate, CalendarDateTime, TimeZoneId},
};

use super::{
    serialize_event,
    tests::{amsterdam, at, event, now, read_back},
};
use crate::fidelity::differences;

fn count(rule: Frequency, times: u32) -> RecurrenceRule {
    let mut rule = RecurrenceRule::new(rule);
    rule.bound = RecurrenceBound::Count(NonZeroU32::new(times).unwrap());
    rule
}

/// `series` with `overrides`, written and read back: what differs, and the document.
fn round_trip(
    mut series: engine_core::calendar::Event,
    rule: RecurrenceRule,
    overrides: Vec<(&str, RecurrenceOverride)>,
) -> (Vec<String>, String) {
    let mut recurrence = Recurrence::from_rule(rule);
    for (at_slot, what) in overrides {
        recurrence.overrides.insert(at(at_slot), what);
    }
    series.recurrence = Some(recurrence);
    let written = serialize_event(&series, now()).unwrap();
    assert_eq!(written.left_out, Vec::<String>::new());
    let differences = differences(&series, &read_back(&written.ical));
    (differences, written.ical.as_str().to_owned())
}

fn moved_and_renamed() -> RecurrenceOverride {
    OverrideBuilder::new()
        .title("Renamed")
        .description("Own notes")
        .build()
        .unwrap()
}

#[test]
fn an_override_of_an_all_day_series_stays_a_date() {
    let day = |d| CalendarDateTime::Date(CalendarDate::new(2026, 7, d).unwrap());
    let mut holiday = event(day(1));
    holiday.duration = "P1D".parse().unwrap();
    let moved = OverrideBuilder::new()
        .start(&day(10))
        .duration("P2D".parse().unwrap())
        .title("Longer")
        .build()
        .unwrap();
    let (differences, text) = round_trip(
        holiday,
        count(Frequency::Weekly, 4),
        vec![
            ("2026-07-08T00:00:00", moved),
            ("2026-07-15T00:00:00", RecurrenceOverride::Excluded),
        ],
    );
    assert_eq!(differences, Vec::<String>::new(), "{text}");
    assert!(text.contains("RECURRENCE-ID;VALUE=DATE:20260708"), "{text}");
    assert!(text.contains("EXDATE;VALUE=DATE:20260715"), "{text}");
    assert!(!text.contains("VTIMEZONE"), "{text}");
}

#[test]
fn an_override_of_a_floating_series_names_no_zone() {
    let floating = event(CalendarDateTime::Floating(at("2026-07-01T07:00:00")));
    let (differences, text) = round_trip(
        floating,
        count(Frequency::Daily, 5),
        vec![
            ("2026-07-03T07:00:00", moved_and_renamed()),
            (
                "2026-07-04T07:00:00",
                OverrideBuilder::new().cancelled().build().unwrap(),
            ),
        ],
    );
    assert_eq!(differences, Vec::<String>::new(), "{text}");
    assert!(text.contains("RECURRENCE-ID:20260703T070000\r\n"), "{text}");
    assert!(!text.contains("TZID"), "{text}");
}

#[test]
fn an_occurrence_that_changes_nothing_is_still_an_occurrence() {
    let series = event(amsterdam("2026-01-05T09:30:00"));
    let (differences, text) = round_trip(
        series,
        count(Frequency::Weekly, 4),
        vec![(
            "2026-01-12T09:30:00",
            OverrideBuilder::new().build().unwrap(),
        )],
    );
    assert_eq!(differences, Vec::<String>::new(), "{text}");
    assert_eq!(text.matches("RECURRENCE-ID").count(), 1, "{text}");
    assert!(!text.contains("RDATE"), "{text}");
}

#[test]
fn a_called_off_series_stays_called_off() {
    let mut series = event(amsterdam("2026-01-05T09:30:00"));
    series.status = EventStatus::Cancelled;
    let (differences, text) = round_trip(
        series,
        count(Frequency::Weekly, 3),
        vec![("2026-01-12T09:30:00", moved_and_renamed())],
    );
    assert_eq!(differences, Vec::<String>::new(), "{text}");
    assert_eq!(text.matches("STATUS:CANCELLED").count(), 2, "{text}");
}

#[test]
fn a_start_a_clock_change_swallows_or_repeats_is_written_as_the_wall_clock_it_is() {
    // 29 March 2026 02:30 does not happen in Amsterdam; 25 October 2026 02:30 happens twice.
    for start in ["2026-03-29T02:30:00", "2026-10-25T02:30:00"] {
        let (differences, text) =
            round_trip(event(amsterdam(start)), count(Frequency::Weekly, 3), vec![]);
        assert_eq!(differences, Vec::<String>::new(), "{start}: {text}");
        let wall = start.replace(['-', ':'], "");
        assert!(
            text.contains(&format!("DTSTART;TZID=Europe/Amsterdam:{wall}\r\n")),
            "{start}: {text}"
        );
        assert_eq!(text.matches("BEGIN:VTIMEZONE").count(), 1, "{text}");
    }
}

#[test]
fn a_series_longer_than_the_zone_is_checked_for_keeps_its_yearly_rules() {
    // 3,000 weeks is fifty-seven years: past the thirty the rules are checked over.
    let (differences, text) = round_trip(
        event(amsterdam("2026-01-05T09:30:00")),
        count(Frequency::Weekly, 3000),
        vec![],
    );
    assert_eq!(differences, Vec::<String>::new());
    assert!(text.contains("RRULE:FREQ=WEEKLY;COUNT=3000"), "{text}");
    let zone = text.split("END:VTIMEZONE").next().unwrap();
    assert_eq!(zone.matches("RRULE:FREQ=YEARLY").count(), 2, "{zone}");
}

#[test]
fn a_series_that_runs_through_the_end_of_daylight_saving_lists_the_change() {
    // Brazil gave up summer time in February 2019; a series from 2018 sees it end.
    let zone = TimeZoneId::iana("America/Sao_Paulo").unwrap();
    let start = CalendarDateTime::Zoned {
        local: at("2018-06-04T09:00:00"),
        zone,
    };
    let (differences, text) = round_trip(event(start), count(Frequency::Weekly, 200), vec![]);
    assert_eq!(differences, Vec::<String>::new());
    let definition = text.split("END:VTIMEZONE").next().unwrap();
    assert!(
        definition.contains("DTSTART:20190217T000000\r\nTZOFFSETFROM:-0200\r\nTZOFFSETTO:-0300"),
        "{definition}"
    );
    assert!(!definition.contains("RRULE"), "{definition}");
}

fn utc(local: &str) -> CalendarDateTime {
    CalendarDateTime::Zoned {
        local: at(local),
        zone: TimeZoneId::utc(),
    }
}

#[test]
fn a_series_read_in_utc_is_written_in_utc_and_names_the_zone_it_left() {
    let mut series = event(utc("2020-04-25T08:00:00"));
    series.source_zone = Some(TimeZoneId::custom("tzone://Microsoft/Custom").unwrap());
    let mut rule = RecurrenceRule::new(Frequency::Weekly);
    rule.bound = RecurrenceBound::Until(at("2020-05-09T23:59:59"));
    let mut recurrence = Recurrence::from_rule(rule);
    recurrence
        .overrides
        .insert(at("2020-05-02T08:00:00"), RecurrenceOverride::Excluded);
    recurrence.overrides.insert(
        at("2020-05-09T08:00:00"),
        OverrideBuilder::new().title("Renamed").build().unwrap(),
    );
    series.recurrence = Some(recurrence);

    let written = serialize_event(&series, now()).unwrap();
    assert_eq!(written.left_out, ["timeZone"]);
    let text = written.ical.as_str();
    assert!(text.contains("DTSTART:20200425T080000Z"), "{text}");
    assert!(text.contains("RECURRENCE-ID:20200509T080000Z"), "{text}");
    assert!(text.contains("EXDATE:20200502T080000Z"), "{text}");
    assert!(text.contains("UNTIL=20200509T235959Z"), "{text}");
    assert!(
        !text.contains("VTIMEZONE") && !text.contains("TZID"),
        "{text}"
    );
    assert!(
        !text.contains("Microsoft"),
        "the dropped zone's name is not written: {text}"
    );
}
