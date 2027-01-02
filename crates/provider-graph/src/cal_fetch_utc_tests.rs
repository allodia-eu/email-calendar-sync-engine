//! A `calendarView/delta` page whose entries are given in UTC, beside entries in the zone asked
//! for. The entries are written by hand in the shape both a personal and a work account answered
//! with on 2 January 2027.

use engine_core::{
    calendar::{Event, RecurrenceOverride},
    ids::CalendarId,
    time::{CalendarDate, CalendarDateTime, LocalDateTime, TimeZoneId},
};
use engine_recurrence::resolve_instant_in;
use serde_json::{Value, json};

use super::{CalendarWindow, EventsPage, events_page};
use crate::{cal_override, test_support::fake_client};

/// `{ start, end }` for two Amsterdam wall clocks (an hour ahead of UTC in early March), or for the
/// midnights of an all-day event.
type Form = fn(&str, &str, bool) -> Value;

/// The UTC form, which most entries have whatever zone `Prefer` names.
fn utc(start: &str, end: &str, all_day: bool) -> Value {
    let at = |time: &str| {
        let zone = TimeZoneId::iana("Europe/Amsterdam").unwrap();
        let local = time.parse().unwrap();
        let instant = resolve_instant_in(
            &CalendarDateTime::Zoned {
                local,
                zone: zone.clone(),
            },
            &zone,
        )
        .unwrap()
        .to_string();
        let wall = if all_day {
            time
        } else {
            instant.trim_end_matches('Z')
        };
        json!({ "dateTime": format!("{wall}.0000000Z"), "timeZone": "tzone://Microsoft/Utc" })
    };
    json!({ "start": at(start), "end": at(end) })
}

/// The form in the zone asked for.
fn asked(start: &str, end: &str, _: bool) -> Value {
    let at =
        |time| json!({ "dateTime": format!("{time}.0000000"), "timeZone": "Europe/Amsterdam" });
    json!({ "start": at(start), "end": at(end) })
}

/// `times` with what every entry carries, and `more`.
fn entry(id: &str, kind: &str, times: Value, more: Value) -> Value {
    let mut entry = json!({
        "id": id, "uid": format!("uid-{id}"), "type": kind, "subject": id, "isAllDay": false,
        "originalStartTimeZone": "Europe/Amsterdam", "originalEndTimeZone": "Europe/Amsterdam",
    });
    for part in [times, more] {
        entry
            .as_object_mut()
            .unwrap()
            .extend(part.as_object().unwrap().clone());
    }
    entry
}

fn all_day() -> Value {
    json!({ "isAllDay": true, "originalStartTimeZone": "tzone://Microsoft/Utc" })
}

fn daily(first: &str, all_day: bool) -> Value {
    json!({
        "isAllDay": all_day,
        "recurrence": {
            "pattern": { "type": "daily", "interval": 1 },
            "range": { "type": "numbered", "startDate": first, "numberOfOccurrences": 3 },
        },
    })
}

/// An edited occurrence of `series`, named by its date in the series' zone.
fn of(series: &str, date: &str, all_day: bool) -> Value {
    json!({
        "isAllDay": all_day, "seriesMasterId": series, "occurrenceId": format!("OID.{series}.{date}"),
    })
}

/// The series and overrides of one page holding every kind of entry, timed and all-day. The late
/// series starts at 00:30 in Amsterdam, which is the day before in UTC.
async fn read(form: Form) -> Vec<Event> {
    let timed = |start: &str, end: &str| form(start, end, false);
    let days =
        |from: &str, to: &str| form(&format!("{from}T00:00:00"), &format!("{to}T00:00:00"), true);
    let page = json!({
        "@odata.deltaLink": "https://graph.test/delta?$deltatoken=x",
        "value": [
            entry("single", "singleInstance", timed("2027-03-10T14:00:00", "2027-03-10T15:00:00"), json!({})),
            entry("day", "singleInstance", days("2027-03-12", "2027-03-13"), all_day()),
            entry("late", "seriesMaster", timed("2027-03-10T00:30:00", "2027-03-10T01:00:00"), daily("2027-03-10", false)),
            entry("days", "seriesMaster", days("2027-03-10", "2027-03-11"), daily("2027-03-10", true)),
            {
                "id": "occurrence", "type": "occurrence", "seriesMasterId": "late",
                "start": { "dateTime": "2027-03-10T00:30:00.0000000", "timeZone": "W. Europe Standard Time" },
                "end": { "dateTime": "2027-03-10T01:00:00.0000000", "timeZone": "W. Europe Standard Time" },
            },
            entry("moved", "exception", timed("2027-03-11T00:45:00", "2027-03-11T01:15:00"), of("late", "2027-03-11", false)),
            entry("moved-day", "exception", days("2027-03-20", "2027-03-21"), of("days", "2027-03-11", true)),
        ],
    });
    // The re-read of a master follows `Prefer`.
    let client = fake_client(vec![
        ("calendarView/delta", page),
        (
            "/events/late?",
            asked("2027-03-10T00:30:00", "2027-03-10T01:00:00", false),
        ),
        (
            "/events/days?",
            asked("2027-03-10T00:00:00", "2027-03-11T00:00:00", true),
        ),
    ]);
    let EventsPage {
        page, overrides, ..
    } = events_page(
        &client,
        &CalendarId::try_from("cal-1").unwrap(),
        None,
        None,
        CalendarWindow::new(
            CalendarDate::new(2027, 3, 1).unwrap(),
            CalendarDate::new(2027, 4, 1).unwrap(),
        ),
        "Europe/Amsterdam",
    )
    .await
    .unwrap();
    let mut events = page.changed;
    cal_override::fold_into(&mut events, overrides);
    events
}

fn local(text: &str) -> LocalDateTime {
    text.parse().unwrap()
}

#[tokio::test]
async fn every_kind_of_entry_reads_the_same_in_utc_and_in_the_zone_asked_for() {
    let (in_utc, in_asked) = (read(utc).await, read(asked).await);
    assert_eq!(in_utc.len(), 4, "two single events and two series");
    for (utc, asked) in in_utc.iter().zip(&in_asked) {
        assert_eq!(utc.start, asked.start, "{}", utc.title);
        assert_eq!(utc.duration, asked.duration, "{}", utc.title);
        assert_eq!(utc.recurrence, asked.recurrence, "{}", utc.title);
    }

    let of = |title: &str| in_utc.iter().find(|event| event.title == title).unwrap();
    let CalendarDateTime::Zoned { local: at, zone } = &of("single").start else {
        panic!("a timed event");
    };
    assert_eq!(
        (at.to_string().as_str(), zone.as_str()),
        ("2027-03-10T14:00:00", "Europe/Amsterdam")
    );
    assert_eq!(
        of("day").start,
        CalendarDateTime::Date(CalendarDate::new(2027, 3, 12).unwrap())
    );

    // Each override is keyed on the occurrence's own day, and says where it moved to.
    for (series, key, start) in [
        ("late", "2027-03-11T00:30:00", "2027-03-11T00:45:00"),
        ("days", "2027-03-11T00:00:00", "2027-03-20T00:00:00"),
    ] {
        let overrides = &of(series).recurrence.as_ref().unwrap().overrides;
        assert_eq!(overrides.len(), 1, "{series}");
        let RecurrenceOverride::Patch(patch) = &overrides[&local(key)] else {
            panic!("{series}: expected a patch");
        };
        assert_eq!(
            patch.get("start").and_then(Value::as_str),
            Some(start),
            "{series}"
        );
    }
}

#[tokio::test]
async fn a_page_mixing_both_forms_keeps_every_event() {
    let page = json!({
        "@odata.deltaLink": "https://graph.test/delta?$deltatoken=x",
        "value": [
            entry("utc", "singleInstance", utc("2027-03-10T14:00:00", "2027-03-10T15:00:00", false), json!({})),
            entry("asked", "singleInstance", asked("2027-03-10T14:00:00", "2027-03-10T15:00:00", false), json!({})),
        ],
    });
    let client = fake_client(vec![("calendarView/delta", page)]);
    let EventsPage { page, .. } = events_page(
        &client,
        &CalendarId::try_from("cal-1").unwrap(),
        None,
        None,
        CalendarWindow::new(
            CalendarDate::new(2027, 3, 1).unwrap(),
            CalendarDate::new(2027, 4, 1).unwrap(),
        ),
        "Europe/Amsterdam",
    )
    .await
    .unwrap();
    assert_eq!(page.changed.len(), 2);
    assert_eq!(page.changed[0].start, page.changed[1].start);
}
