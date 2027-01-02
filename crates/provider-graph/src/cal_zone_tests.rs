//! A timed event is stored in the zone it was authored in, whatever zone the pass read it in.

use engine_core::{ids::CalendarId, time::CalendarDateTime};
use serde_json::{Value, json};

use super::read_as_asked;
use crate::cal_normalize::event_from_json;

fn event_of(entry: &Value) -> engine_core::calendar::Event {
    event_from_json(entry, &CalendarId::try_from("cal-1").unwrap()).unwrap()
}

/// A single instance read in `read_zone`, authored in the named start and end zones.
fn entry(read_zone: &str, start: &str, end: &str, authored: (&str, &str)) -> Value {
    json!({
        "id": "e", "iCalUId": "u", "subject": "one-off",
        "start": { "dateTime": start, "timeZone": read_zone },
        "end": { "dateTime": end, "timeZone": read_zone },
        "originalStartTimeZone": authored.0,
        "originalEndTimeZone": authored.1,
    })
}

fn zoned(value: &CalendarDateTime) -> (String, String) {
    let CalendarDateTime::Zoned { local, zone } = value else {
        panic!("a timed event is zoned, got {value:?}");
    };
    (local.to_string(), zone.as_str().to_owned())
}

fn pair(local: &str, zone: &str) -> (String, String) {
    (local.to_owned(), zone.to_owned())
}

#[test]
fn an_event_read_in_the_display_zone_is_stored_in_its_authoring_zone() {
    let event = event_of(&entry(
        "UTC",
        "2026-08-03T07:00:00.0000000",
        "2026-08-03T07:30:00.0000000",
        ("W. Europe Standard Time", "W. Europe Standard Time"),
    ));
    assert_eq!(
        zoned(&event.start),
        pair("2026-08-03T09:00:00", "Europe/Berlin")
    );
    assert_eq!(event.duration, "PT30M".parse().unwrap());
}

#[test]
fn graphs_own_utc_name_and_iana_names_are_placed() {
    let utc = event_of(&entry(
        "Europe/Amsterdam",
        "2026-08-03T09:00:00",
        "2026-08-03T10:00:00",
        ("tzone://Microsoft/Utc", "tzone://Microsoft/Utc"),
    ));
    assert_eq!(zoned(&utc.start), pair("2026-08-03T07:00:00", "Etc/UTC"));

    let iana = event_of(&entry(
        "UTC",
        "2026-08-03T07:00:00",
        "2026-08-03T08:00:00",
        ("Asia/Tokyo", "Asia/Tokyo"),
    ));
    assert_eq!(
        zoned(&iana.start),
        pair("2026-08-03T16:00:00", "Asia/Tokyo")
    );
}

#[test]
fn the_end_follows_the_start_into_its_zone_across_a_dst_change() {
    // 2026-03-29 is the last Sunday of March: Berlin skips 02:00 to 03:00 at 01:00 UTC. An end
    // authored in another zone still lands in the start's, where the duration is measured.
    let event = event_of(&entry(
        "UTC",
        "2026-03-29T00:30:00",
        "2026-03-29T01:30:00",
        ("W. Europe Standard Time", "Pacific Standard Time"),
    ));
    assert_eq!(
        zoned(&event.start),
        pair("2026-03-29T01:30:00", "Europe/Berlin")
    );
    // One hour of real time, two on the wall clock the model measures a duration on.
    assert_eq!(event.duration, "PT2H".parse().unwrap());

    let after = event_of(&entry(
        "UTC",
        "2026-03-29T01:30:00",
        "2026-03-29T02:00:00",
        ("W. Europe Standard Time", "W. Europe Standard Time"),
    ));
    assert_eq!(
        zoned(&after.start),
        pair("2026-03-29T03:30:00", "Europe/Berlin")
    );
}

/// 2026-10-25 is the last Sunday of October: Berlin repeats 02:00 to 03:00, from 01:00 UTC. A
/// conversion whose wall-clock values do not lead back to the instants read keeps both as read.
#[test]
fn an_event_the_repeated_hour_cannot_hold_keeps_its_endpoints_as_read() {
    let authored = ("W. Europe Standard Time", "W. Europe Standard Time");
    // 02:30 summer time to 02:10 winter time: forty minutes, an end before the start on the
    // wall clock.
    let across = event_of(&entry(
        "UTC",
        "2026-10-25T00:30:00",
        "2026-10-25T01:10:00",
        authored,
    ));
    assert_eq!(zoned(&across.start), pair("2026-10-25T00:30:00", "Etc/UTC"));
    assert_eq!(across.duration, "PT40M".parse().unwrap());
    // 02:30 winter time is the second 02:30 of the day: the wall clock names the first.
    let second = event_of(&entry(
        "UTC",
        "2026-10-25T01:30:00",
        "2026-10-25T02:30:00",
        authored,
    ));
    assert_eq!(zoned(&second.start), pair("2026-10-25T01:30:00", "Etc/UTC"));
    // Before and after the repeated hour, the wall clock leads back: moved.
    let clear = event_of(&entry(
        "UTC",
        "2026-10-25T03:00:00",
        "2026-10-25T04:00:00",
        authored,
    ));
    assert_eq!(
        zoned(&clear.start),
        pair("2026-10-25T04:00:00", "Europe/Berlin")
    );
}

#[test]
fn an_unplaceable_authoring_zone_keeps_the_endpoint_as_read() {
    for name in ["tzone://Microsoft/Custom", "No Such Zone"] {
        let event = event_of(&entry(
            "UTC",
            "2026-08-03T07:00:00",
            "2026-08-03T08:00:00",
            (name, name),
        ));
        assert_eq!(zoned(&event.start), pair("2026-08-03T07:00:00", "Etc/UTC"));
    }
}

#[test]
fn an_event_without_an_authoring_zone_keeps_the_endpoint_as_read() {
    let mut value = entry(
        "UTC",
        "2026-08-03T07:00:00",
        "2026-08-03T08:00:00",
        ("", ""),
    );
    let object = value.as_object_mut().unwrap();
    object.remove("originalStartTimeZone");
    object.remove("originalEndTimeZone");
    assert_eq!(
        zoned(&event_of(&value).start),
        pair("2026-08-03T07:00:00", "Etc/UTC")
    );
}

#[test]
fn an_all_day_event_is_untouched() {
    let mut value = entry(
        "UTC",
        "2026-08-03T00:00:00",
        "2026-08-04T00:00:00",
        ("Tokyo Standard Time", "Tokyo Standard Time"),
    );
    value["isAllDay"] = true.into();
    let event = event_of(&value);
    assert!(event.is_all_day());
    assert!(matches!(event.start, CalendarDateTime::Date(_)));
}

#[test]
fn a_series_master_already_read_in_its_own_zone_is_unchanged() {
    let event = event_of(&entry(
        "Europe/Amsterdam",
        "2026-08-03T09:00:00",
        "2026-08-03T09:30:00",
        ("W. Europe Standard Time", "W. Europe Standard Time"),
    ));
    assert_eq!(
        zoned(&event.start),
        pair("2026-08-03T09:00:00", "Europe/Amsterdam")
    );
}

/// `entry` as `calendarView/delta` gives every entry but an occurrence: in UTC, whatever zone is
/// asked for.
fn utc_entry(start: &str, end: &str, authored: &str) -> Value {
    entry(
        "tzone://Microsoft/Utc",
        &format!("{start}.0000000Z"),
        &format!("{end}.0000000Z"),
        (authored, authored),
    )
}

fn as_asked(mut value: Value, asked: &str) -> Value {
    read_as_asked(&mut value, asked);
    value
}

#[test]
fn an_entry_given_in_utc_reads_as_the_same_entry_given_in_the_zone_asked_for() {
    for authored in [
        "W. Europe Standard Time",
        "Europe/Amsterdam",
        "America/New_York",
        "tzone://Microsoft/Utc",
        "tzone://Microsoft/Custom",
    ] {
        let given = event_of(&as_asked(
            utc_entry("2027-03-10T22:30:00", "2027-03-10T23:30:00", authored),
            "Europe/Amsterdam",
        ));
        let asked = event_of(&entry(
            "Europe/Amsterdam",
            "2027-03-10T23:30:00.0000000",
            "2027-03-11T00:30:00.0000000",
            (authored, authored),
        ));
        assert_eq!(
            (given.start, given.duration),
            (asked.start, asked.duration),
            "{authored}"
        );
    }
}

#[test]
fn an_all_day_entry_given_in_utc_keeps_the_dates_of_its_midnights() {
    for asked in ["America/Los_Angeles", "UTC", "Pacific/Auckland"] {
        let mut value = utc_entry(
            "2027-03-12T00:00:00",
            "2027-03-14T00:00:00",
            "tzone://Microsoft/Utc",
        );
        value["isAllDay"] = true.into();
        let event = event_of(&as_asked(value, asked));
        assert_eq!(
            event.start,
            CalendarDateTime::Date("2027-03-12".parse().unwrap()),
            "{asked}"
        );
        assert_eq!(event.duration, "P2D".parse().unwrap(), "{asked}");
    }
}

#[test]
fn an_entry_already_in_the_zone_asked_for_is_left_alone() {
    let given = entry(
        "Europe/Amsterdam",
        "2027-03-10T23:30:00.0000000",
        "2027-03-11T00:30:00.0000000",
        ("W. Europe Standard Time", "W. Europe Standard Time"),
    );
    assert_eq!(as_asked(given.clone(), "Europe/Amsterdam"), given);
}

/// 01:30 UTC on 2026-10-25 is the second 02:30 of that day in Amsterdam, and that wall clock names
/// the first.
#[test]
fn an_instant_the_asked_zones_clock_repeats_stays_exact() {
    let given = |authored| {
        event_of(&as_asked(
            utc_entry("2026-10-25T01:30:00", "2026-10-25T02:30:00", authored),
            "Europe/Amsterdam",
        ))
    };
    assert_eq!(
        zoned(&given("W. Europe Standard Time").start),
        pair("2026-10-25T01:30:00", "Etc/UTC")
    );
    assert_eq!(
        zoned(&given("Asia/Tokyo").start),
        pair("2026-10-25T10:30:00", "Asia/Tokyo")
    );
}

#[test]
fn a_time_that_cannot_be_read_is_left_for_its_reader_to_refuse() {
    let given = utc_entry("2027-03-10Tnoon", "2027-03-10T23:30:00", "Europe/Amsterdam");
    let value = as_asked(given, "Europe/Amsterdam");
    assert!(event_from_json(&value, &CalendarId::try_from("cal-1").unwrap()).is_err());
}
