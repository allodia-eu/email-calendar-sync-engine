//! The pointers a location edit writes into a JSCalendar PatchObject.
//!
//! JSCalendar has no scalar location: `locations` is a **map** of id → `Location` object
//! (RFC 8984 §4.2.5). So renaming "the location" means renaming the one already on the event,
//! and its id lives only in the preserved `raw_jscalendar`, which is why the read path keeps it.
//! Patching `locations/<id>/name` leaves that location's coordinates, its `locationTypes` and any
//! other location the event has exactly as they were; replacing the whole map would discard
//! them, so the whole map is written only where there is none.

use engine_core::calendar::{Event, RecurrenceOverride};
use engine_provider::TextEdit;
use serde_json::{Map, Value, json};

use crate::calendar_write::{NEW_LOCATION_ID, escape_pointer};

/// What an event, or one occurrence's override of it, already holds for locations.
enum Held {
    /// A location, by its id in the map.
    Named(String),
    /// A map, though no id in it could be read.
    Map,
    /// No map at all.
    Nothing,
    /// An occurrence's override that removes the series' locations: it has none of its own,
    /// and the series' are not its to rename.
    Removed,
}

/// The pointers a location edit writes, relative to what it patches: the event itself, or the
/// override entry of the occurrence whose original start is `at`.
///
/// A location the entry or the event has is renamed in place. Where neither has a map, the whole
/// map goes in at once, holding one location at a fresh id: a pointer into a map the server does
/// not have is an `invalidPatch` (RFC 8620 §5.3). Clearing removes the whole map, which is the
/// only honest reading of "this event has no location".
pub(crate) fn location_edit(
    base: &Event,
    at: Option<&str>,
    edit: &TextEdit,
) -> Vec<(String, Value)> {
    let name = match edit {
        TextEdit::Clear => return vec![("locations".to_owned(), Value::Null)],
        TextEdit::Set(name) => name,
    };
    match held(base, at) {
        Held::Named(id) => vec![(
            format!("locations/{}/name", escape_pointer(&id)),
            json!(name),
        )],
        Held::Map => vec![(
            format!("locations/{NEW_LOCATION_ID}"),
            json!({ "@type": "Location", "name": name }),
        )],
        Held::Nothing | Held::Removed => vec![(
            "locations".to_owned(),
            json!({ NEW_LOCATION_ID: { "@type": "Location", "name": name } }),
        )],
    }
}

/// The whole override entry for the occurrence originally at `start`, when this edit writes the
/// occurrence's `locations` itself (a clear, or a map of its own) and the entry already exists.
///
/// In a PatchObject, `null` removes a key, so `recurrenceOverrides/<start>/locations: null`
/// removes a key the entry may not have: Stalwart accepts it and the occurrence keeps its place
/// (measured). For the occurrence to have no location, the entry has to *hold*
/// `"locations": null`, and only assigning the entry whole writes that. A map of its own beside
/// the entry's pointer keys (`locations/<id>: null`, `locations/<id>/name`) would overlap them,
/// which RFC 8984 forbids. So the entry keeps its other keys, drops its own location keys, and
/// takes this edit's properties.
///
/// The entry is copied from the preserved raw where there is one, so nothing the projection
/// leaves out is lost; else from the projection. As with `calendar_patch`'s `has_entry`, an entry
/// changed elsewhere between the read and this write is replaced by this one.
pub(crate) fn whole_entry(
    base: &Event,
    start: &str,
    properties: &Map<String, Value>,
) -> Option<Value> {
    if !properties.contains_key("locations") {
        return None;
    }
    let at = start.parse().ok()?;
    let Some(RecurrenceOverride::Patch(patch)) = base.recurrence.as_ref()?.overrides.get(&at)
    else {
        return None;
    };
    let raw = base
        .raw_jscalendar
        .as_ref()
        .and_then(|raw| serde_json::from_str::<Value>(raw.as_str()).ok())
        .and_then(|raw| {
            raw.get("recurrenceOverrides")?
                .get(start)?
                .as_object()
                .cloned()
        });
    let kept = raw.unwrap_or_else(|| {
        patch
            .iter()
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect()
    });
    let mut entry: Map<String, Value> = kept
        .into_iter()
        .filter(|(name, _)| name != "locations" && !name.starts_with("locations/"))
        .collect();
    entry.extend(properties.clone());
    Some(Value::Object(entry))
}

/// What the edit at `at` finds: the occurrence's own override first, then the event.
///
/// Read off the preserved JSCalendar payload, as the override shape is (`calendar_patch`'s
/// `is_overridden`), with the same window: a location added elsewhere between the read and this
/// write is replaced by the map this edit assigns. An event with no raw (never synced from this
/// transport) is read off its projection, which carries no ids: a location there means a map.
fn held(base: &Event, at: Option<&str>) -> Held {
    let raw = base
        .raw_jscalendar
        .as_ref()
        .and_then(|raw| serde_json::from_str::<Value>(raw.as_str()).ok());
    let Some(raw) = raw else {
        return if base.locations.is_empty() {
            Held::Nothing
        } else {
            Held::Map
        };
    };
    let entry = at.and_then(|start| raw.get("recurrenceOverrides")?.get(start));
    match entry.map_or(Held::Nothing, held_in) {
        Held::Nothing => held_in(&raw),
        found => found,
    }
}

/// What one JSCalendar object, or a PatchObject over one, holds for locations.
fn held_in(object: &Value) -> Held {
    match object.get("locations") {
        Some(Value::Object(map)) => {
            return map.keys().next().cloned().map_or(Held::Map, Held::Named);
        }
        Some(Value::Null) => return Held::Removed,
        _ => {}
    }
    // A PatchObject may name a location by pointer rather than hold the map, and `null` at
    // `locations/<id>` removes that one.
    let mut removed = false;
    let pointed = object.as_object().and_then(|entry| {
        entry.iter().find_map(|(key, value)| {
            let rest = key.strip_prefix("locations/")?;
            let (id, inner) = rest.split_once('/').unwrap_or((rest, ""));
            if inner.is_empty() && value.is_null() {
                removed = true;
                return None;
            }
            Some(id.replace("~1", "/").replace("~0", "~"))
        })
    });
    match pointed {
        Some(id) => Held::Named(id),
        None if removed => Held::Removed,
        None => Held::Nothing,
    }
}

#[cfg(test)]
#[path = "calendar_patch_location_tests.rs"]
mod tests;
