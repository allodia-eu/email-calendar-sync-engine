//! Whose calendar a `calendarList` entry is (`calendar_from_json`).

use engine_core::calendar::CalendarProvenance;
use serde_json::Value;

use super::calendar_from_json;

/// Four calendars another account shared with this one, one per role.
const SHARED_ROLES: &str = include_str!("../tests/fixtures/calendar/calendars_shared_roles.json");

#[test]
fn a_calendar_is_the_accounts_own_shared_in_subscribed_or_made_by_google() {
    let kind = |id: &str, role: &str, primary: bool| {
        let mut entry = serde_json::json!({ "id": id, "accessRole": role, "summary": "x" });
        if primary {
            entry["primary"] = true.into();
        }
        calendar_from_json(&entry).unwrap().provenance
    };
    assert_eq!(
        kind("me@example.test", "owner", true),
        CalendarProvenance::Own
    );
    assert_eq!(
        kind("abc@group.calendar.google.com", "owner", false),
        CalendarProvenance::Own
    );
    assert_eq!(
        kind("abc@import.calendar.google.com", "reader", false),
        CalendarProvenance::Subscribed
    );
    for id in [
        "en.dutch#holiday@group.v.calendar.google.com",
        "addressbook#contacts@group.v.calendar.google.com",
    ] {
        assert_eq!(kind(id, "reader", false), CalendarProvenance::Generated);
    }
    // The four shared fixtures, one per role.
    let doc: Value = serde_json::from_str(SHARED_ROLES).unwrap();
    for entry in doc["items"].as_array().unwrap() {
        assert_eq!(
            calendar_from_json(entry).unwrap().provenance,
            CalendarProvenance::Shared
        );
    }
}
