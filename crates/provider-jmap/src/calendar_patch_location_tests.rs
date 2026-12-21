use engine_core::{
    calendar::{Event, Frequency, Location, Recurrence, RecurrenceOverride, RecurrenceRule},
    ids::{CalendarId, EventId, Uid},
    membership::Memberships,
    patch::PatchObject,
    raw::RawJsCalendar,
    time::{CalendarDateTime, TimeZoneId, UtcDateTime},
};
use engine_provider::{EventEdit, EventPatch, Occurrence, PatchTarget};
use serde_json::{Value, json};

use super::*;

const OCCURRENCE: &str = "2026-08-08T09:00:00";

fn event(raw: Option<&Value>) -> Event {
    let mut event = Event::new(
        EventId::try_from("l").unwrap(),
        Uid::new("evt-1@test.local").unwrap(),
        Memberships::of_one(CalendarId::try_from("b").unwrap()),
        zoned("2026-08-01T09:00:00"),
    );
    event.raw_jscalendar = raw.map(|raw| RawJsCalendar::new(raw.to_string()));
    event
}

fn zoned(local: &str) -> CalendarDateTime {
    CalendarDateTime::Zoned {
        local: local.parse().unwrap(),
        zone: TimeZoneId::iana("Europe/Amsterdam").unwrap(),
    }
}

fn set(name: &str) -> TextEdit {
    TextEdit::Set(name.to_owned())
}

#[test]
fn an_event_without_a_map_is_given_the_whole_map() {
    let base = event(Some(&json!({ "title": "Standup" })));
    assert_eq!(
        location_edit(&base, None, &set("Room B")),
        [(
            "locations".to_owned(),
            json!({ "1": { "@type": "Location", "name": "Room B" } })
        )]
    );
}

#[test]
fn a_location_the_event_has_is_renamed_in_place() {
    let base = event(Some(
        &json!({ "locations": { "x/1": { "name": "Room A" } } }),
    ));
    assert_eq!(
        location_edit(&base, None, &set("Room B")),
        [("locations/x~11/name".to_owned(), json!("Room B"))]
    );
}

#[test]
fn an_empty_map_takes_a_location_at_a_fresh_id() {
    let base = event(Some(&json!({ "locations": {} })));
    assert_eq!(
        location_edit(&base, None, &set("Room B")),
        [(
            "locations/1".to_owned(),
            json!({ "@type": "Location", "name": "Room B" })
        )]
    );
}

#[test]
fn an_occurrence_with_a_location_of_its_own_keeps_its_others() {
    // The series has no map, but this occurrence's override has two locations: replacing the
    // map would lose the second.
    let base = event(Some(&json!({
        "recurrenceOverrides": { OCCURRENCE: {
            "locations": { "a": { "name": "Room A" }, "b": { "name": "Lobby" } },
        } },
    })));
    assert_eq!(
        location_edit(&base, Some(OCCURRENCE), &set("Room B")),
        [("locations/a/name".to_owned(), json!("Room B"))]
    );
}

#[test]
fn an_override_that_points_at_a_location_is_renamed_through_that_id() {
    let base = event(Some(&json!({
        "recurrenceOverrides": { OCCURRENCE: { "locations/z/name": "Room A" } },
    })));
    assert_eq!(
        location_edit(&base, Some(OCCURRENCE), &set("Room B")),
        [("locations/z/name".to_owned(), json!("Room B"))]
    );
}

#[test]
fn an_occurrence_without_a_location_of_its_own_renames_the_series_one() {
    let base = event(Some(&json!({
        "locations": { "s": { "name": "Room A" } },
        "recurrenceOverrides": { OCCURRENCE: { "title": "Moved" } },
    })));
    assert_eq!(
        location_edit(&base, Some(OCCURRENCE), &set("Room B")),
        [("locations/s/name".to_owned(), json!("Room B"))]
    );
}

#[test]
fn an_event_without_raw_but_with_a_location_adds_one_beside_it() {
    // No ids to rename by, but a location means the server has a map: assigning it whole
    // would discard what is there.
    let mut base = event(None);
    base.locations = vec![Location::named("Room A")];
    assert_eq!(
        location_edit(&base, None, &set("Room B")),
        [(
            "locations/1".to_owned(),
            json!({ "@type": "Location", "name": "Room B" })
        )]
    );
}

#[test]
fn an_event_without_raw_or_a_location_is_given_the_whole_map() {
    assert_eq!(
        location_edit(&event(None), None, &set("Room B"))[0].0,
        "locations"
    );
}

#[test]
fn clearing_removes_the_whole_map() {
    let base = event(Some(&json!({ "locations": { "a": { "name": "Room A" } } })));
    assert_eq!(
        location_edit(&base, None, &TextEdit::Clear),
        [("locations".to_owned(), Value::Null)]
    );
}

/// A series with location `1`, whose occurrence at [`OCCURRENCE`] Stalwart keeps as `entry`.
fn overridden(entry: &[(&str, Value)]) -> Event {
    let entry: serde_json::Map<String, Value> = entry
        .iter()
        .map(|(name, value)| ((*name).to_owned(), value.clone()))
        .collect();
    let raw = json!({
        "locations": { "1": { "name": "Room 9" } },
        "recurrenceOverrides": { OCCURRENCE: entry.clone() },
    });
    let mut base = event(Some(&raw));
    let mut series = Recurrence::from_rule(RecurrenceRule::new(Frequency::Weekly));
    series.overrides.insert(
        OCCURRENCE.parse().unwrap(),
        RecurrenceOverride::Patch(PatchObject::new(entry).unwrap()),
    );
    base.recurrence = Some(series);
    base
}

fn instance_patch(base: &Event, patch: EventPatch) -> Value {
    let edit = EventEdit::new(
        base,
        PatchTarget::Instance(Occurrence::starting(zoned(OCCURRENCE))),
        patch,
    );
    Value::Object(crate::calendar_patch::patch_to_json(base, &edit, None).unwrap())
}

fn stamp() -> UtcDateTime {
    "2026-07-14T10:00:00Z".parse().unwrap()
}

#[test]
fn a_location_in_an_existing_entry_is_written_to_the_entrys_own_key() {
    // With the series holding location `1`, the entry holds the key `locations/1/name`, not a
    // map. Only the escaped key reaches it; `…/locations/1/name` is an `invalidPatch` there.
    let base = overridden(&[("locations/1/name", json!("Room 7"))]);
    assert_eq!(
        instance_patch(&base, EventPatch::new(stamp()).location("Room 7b")),
        json!({ "recurrenceOverrides/2026-08-08T09:00:00/locations~11~1name": "Room 7b" })
    );
}

#[test]
fn clearing_an_occurrences_location_rewrites_its_entry_whole() {
    // `null` at `…/locations` would remove a key the entry does not have, and change nothing.
    let base = overridden(&[
        ("title", json!("Moved")),
        ("locations/1/name", json!("Room 7")),
    ]);
    assert_eq!(
        instance_patch(&base, EventPatch::new(stamp()).clear_location()),
        json!({ "recurrenceOverrides/2026-08-08T09:00:00": { "title": "Moved", "locations": null } })
    );
}

#[test]
fn an_occurrence_that_removes_the_series_locations_is_given_its_own_map() {
    // The override says this occurrence has no place: the series' location is not its to
    // rename, so the occurrence gets a map of its own.
    for entry in [json!({ "locations": null }), json!({ "locations/s": null })] {
        let base = event(Some(&json!({
            "locations": { "s": { "name": "Room 9" } },
            "recurrenceOverrides": { OCCURRENCE: entry },
        })));
        assert_eq!(
            location_edit(&base, Some(OCCURRENCE), &set("Room B")),
            [(
                "locations".to_owned(),
                json!({ "1": { "@type": "Location", "name": "Room B" } })
            )],
            "{entry}"
        );
    }
}

#[test]
fn a_map_of_its_own_replaces_the_entrys_pointer_keys_whole() {
    // The entry drops one of the series' locations by pointer. A map of its own written beside
    // `locations/a: null` would overlap it, so the entry is assigned whole without it.
    let base = overridden(&[("title", json!("Moved")), ("locations/a", Value::Null)]);
    assert_eq!(
        instance_patch(&base, EventPatch::new(stamp()).location("Room B")),
        json!({ "recurrenceOverrides/2026-08-08T09:00:00": {
            "title": "Moved",
            "locations": { "1": { "@type": "Location", "name": "Room B" } },
        } })
    );
}

#[test]
fn an_entry_written_whole_keeps_what_its_raw_holds() {
    // The projection leaves `@type` out of an override; the raw keeps it, and so does the write.
    let mut base = overridden(&[("title", json!("Moved"))]);
    base.raw_jscalendar = Some(RawJsCalendar::new(
        json!({ "recurrenceOverrides": { OCCURRENCE: { "@type": "Event", "title": "Moved" } } })
            .to_string(),
    ));
    assert_eq!(
        instance_patch(&base, EventPatch::new(stamp()).clear_location()),
        json!({ "recurrenceOverrides/2026-08-08T09:00:00": {
            "@type": "Event",
            "title": "Moved",
            "locations": null,
        } })
    );
}
