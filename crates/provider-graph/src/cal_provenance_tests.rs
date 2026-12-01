//! Whose calendar a Graph calendar is, and the reminder an event carries.

use engine_core::calendar::{Alert, CalendarProvenance, Trigger};
use serde_json::Value;

use super::{alerts, calendar_from_json};

const CALENDAR: &str = include_str!("../tests/fixtures/calendar/calendar.json");
const CALENDARS: &str = include_str!("../tests/fixtures/calendar/calendars.json");
const CALENDARS_WORK: &str = include_str!("../tests/fixtures/calendar/calendars_work.json");

fn json(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

fn provenances(fixture: &str) -> Vec<CalendarProvenance> {
    json(fixture)["value"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| calendar_from_json(c).unwrap().provenance)
        .collect()
}

#[test]
fn an_ics_subscription_is_a_subscription_and_the_users_own_calendar_is_own() {
    // Captured: the subscriptions have no owner, are read-only and removable.
    assert_eq!(
        provenances(CALENDARS_WORK),
        [
            CalendarProvenance::Own,
            CalendarProvenance::Subscribed,
            CalendarProvenance::Subscribed
        ]
    );
    assert_eq!(
        provenances(CALENDARS),
        [CalendarProvenance::Own, CalendarProvenance::Own]
    );
}

#[test]
fn a_calendar_another_user_shared_in_is_shared_and_a_read_only_one_of_the_service_is_generated() {
    let mut shared = json(CALENDAR);
    shared["isSharedWithMe"] = true.into();
    shared["owner"] = serde_json::json!({ "name": "Dave", "address": "dave@example.test" });
    assert_eq!(
        calendar_from_json(&shared).unwrap().provenance,
        CalendarProvenance::Shared
    );
    shared["canEdit"] = false.into();
    assert_eq!(
        calendar_from_json(&shared).unwrap().provenance,
        CalendarProvenance::Shared,
        "read-only sharing is still sharing"
    );
    let mut service = json(CALENDAR);
    service["isSharedWithMe"] = false.into();
    service["canEdit"] = false.into();
    assert_eq!(
        calendar_from_json(&service).unwrap().provenance,
        CalendarProvenance::Generated
    );
}

#[test]
fn a_reminder_after_the_start_or_in_part_minutes_is_read_not_dropped() {
    let reminder = |minutes: serde_json::Value| {
        alerts(&serde_json::json!({ "isReminderOn": true, "reminderMinutesBeforeStart": minutes }))
    };
    let after = reminder(serde_json::json!(-10));
    let Trigger::Offset {
        offset,
        relative_to,
    } = &after[0].trigger
    else {
        panic!("{after:?}");
    };
    assert_eq!(offset.to_string(), "PT10M", "after the start, not before");
    assert_eq!(*relative_to, engine_core::calendar::RelativeTo::Start);
    assert_eq!(
        reminder(serde_json::json!(7.5)),
        [Alert::display(Trigger::before_start(
            "PT7M30S".parse().unwrap()
        ))]
    );
    assert_eq!(reminder(serde_json::json!(0)).len(), 1, "at the start");
    assert_eq!(reminder(serde_json::json!("soon")), Vec::<Alert>::new());
}
