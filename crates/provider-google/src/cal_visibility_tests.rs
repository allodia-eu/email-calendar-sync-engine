//! `Calendar::is_visible` from `calendarList`'s `selected` and `hidden`.

use serde_json::Value;

use super::*;

const CALENDARS: &str = include_str!("../tests/fixtures/calendar/calendars.json");

#[test]
fn a_calendar_is_visible_where_calendar_list_selects_it_and_has_not_hidden_it() {
    // `calendarList.selected`: "whether the calendar content shows up in the calendar UI",
    // default false; `hidden`: only sent, as true, for a calendar hidden from the list.
    let visible = |entry: serde_json::Value| calendar_from_json(&entry).unwrap().is_visible;
    assert_eq!(
        visible(serde_json::json!({ "id": "a", "selected": true })),
        Some(true)
    );
    assert_eq!(
        visible(serde_json::json!({ "id": "a", "selected": false })),
        Some(false)
    );
    assert_eq!(visible(serde_json::json!({ "id": "a" })), Some(false));
    assert_eq!(
        visible(serde_json::json!({ "id": "a", "selected": true, "hidden": true })),
        Some(false)
    );
    // The observed list: both entries were selected.
    let doc: Value = serde_json::from_str(CALENDARS).unwrap();
    assert!(
        doc["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| calendar_from_json(c).unwrap().is_visible == Some(true))
    );
}
