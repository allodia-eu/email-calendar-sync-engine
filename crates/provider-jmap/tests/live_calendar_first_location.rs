//! Gated live checks that a place can be given to an event that has none, and to one occurrence
//! of a series, against Stalwart.
//!
//! JSCalendar keeps an event's places in a `locations` map, and a PatchObject pointer may address
//! only what already exists (RFC 8620 §5.3). An event created without a place has no map, so
//! `locations/<id>` is refused; the whole map has to be assigned. An occurrence's override is
//! kept by Stalwart as a PatchObject against the series, so what a write into it may address
//! depends on what the series holds. The fake executor accepts every shape, so only a server can
//! say which ones land. Skips with no `STALWART_HTTP_ADDR`.

mod common;

use core::num::NonZeroU32;

use common::*;
use engine_core::{
    calendar::{Event, Frequency, RecurrenceBound, RecurrenceOverride, RecurrenceRule},
    ids::Uid,
    time::LocalDateTime,
};
use engine_provider::{
    CalendarWrites, DraftRecurrence, EventDeletion, EventDraft, EventEdit, EventPatch, Occurrence,
    PatchTarget,
};
use provider_jmap::JmapProvider;
use serde_json::Value;

const UID: &str = "live-jmap-first-location@test.local";
const SERIES_START: &str = "2026-09-07T09:30:00";
/// An occurrence given a place before the series has any override.
const PLACED: &str = "2026-09-14T09:30:00";
/// An occurrence moved first, then given a place inside its existing override.
const MOVED: &str = "2026-09-21T09:30:00";

#[tokio::test]
async fn a_first_place_lands_on_an_occurrence_and_on_the_series() {
    let Some(provider) = setup("a_first_place_lands_on_an_occurrence_and_on_the_series").await
    else {
        return;
    };
    pre_clean(&provider, UID).await;
    let mut weekly = RecurrenceRule::new(Frequency::Weekly);
    weekly.bound = RecurrenceBound::Count(NonZeroU32::new(6).unwrap());
    provider
        .create_event(
            &account(),
            &EventDraft::new(
                calendar(&provider).await,
                Uid::new(UID).unwrap(),
                "Live JMAP first location probe",
                amsterdam(SERIES_START),
                amsterdam("2026-09-07T10:00:00"),
                stamp(),
            )
            .repeating(DraftRecurrence::new(weekly)),
        )
        .await
        .expect("create a recurring event without a place");
    let one = |start: &str| PatchTarget::Instance(Occurrence::starting(amsterdam(start)));
    let place = |name: &str| EventPatch::new(stamp()).location(name);

    // The series has no map and no override: the occurrence's override assigns the map.
    write(
        &provider,
        one(PLACED),
        place("Room 7"),
        "a first place for one occurrence",
    )
    .await;
    // An existing override, on a series with no map: the entry is given its own map, and then
    // renamed through the entry's own key.
    let moved = EventPatch::new(stamp())
        .start(amsterdam("2026-09-21T11:00:00"))
        .end(amsterdam("2026-09-21T11:30:00"));
    write(&provider, one(MOVED), moved, "move another occurrence").await;
    write(
        &provider,
        one(MOVED),
        place("Room 8"),
        "a first place in an override",
    )
    .await;
    write(
        &provider,
        one(MOVED),
        place("Room 8b"),
        "a rename in an override",
    )
    .await;
    // The series, which has no map of its own.
    write(
        &provider,
        PatchTarget::Series,
        place("Room 9"),
        "a first place for the series",
    )
    .await;
    // Stalwart now keeps the occurrence's place as a pointer against the series' location.
    let stored = write(
        &provider,
        one(PLACED),
        place("Room 7b"),
        "the own place renamed",
    )
    .await;

    assert_eq!(
        series_place(&stored),
        Some("Room 9"),
        "the series keeps its place"
    );
    let placed = entry(&stored, PLACED);
    assert_eq!(
        place_in(&placed),
        ["Room 7b"],
        "one place of its own: {placed}"
    );
    let moved = entry(&stored, MOVED);
    assert_eq!(place_in(&moved), ["Room 8b"], "{moved}");
    assert_eq!(
        moved.get("start").and_then(Value::as_str),
        Some("2026-09-21T11:00:00"),
        "the moved occurrence keeps its move: {moved}"
    );

    // An occurrence without a place, though the series has one, then given one again.
    let cleared = EventPatch::new(stamp()).clear_location();
    let stored = write(&provider, one(PLACED), cleared, "the own place cleared").await;
    let placed = entry(&stored, PLACED);
    assert!(place_in(&placed).is_empty(), "no place on it: {placed}");
    assert_eq!(
        series_place(&stored),
        Some("Room 9"),
        "the series keeps its place"
    );
    let stored = write(&provider, one(PLACED), place("Room 7c"), "a place again").await;
    let placed = entry(&stored, PLACED);
    assert_eq!(place_in(&placed), ["Room 7c"], "{placed}");
    assert_eq!(
        series_place(&stored),
        Some("Room 9"),
        "the series keeps its place"
    );

    provider
        .delete_event(&account(), None, &EventDeletion::of(&stored))
        .await
        .expect("delete the probe series");
}

/// Writes `patch` to the probe series as it is stored now, and reads the series back.
async fn write(
    provider: &JmapProvider,
    target: PatchTarget,
    patch: EventPatch,
    what: &str,
) -> Event {
    let base = require(provider, UID).await;
    provider
        .patch_event(&account(), &base, &EventEdit::new(&base, target, patch))
        .await
        .unwrap_or_else(|err| panic!("the server accepts {what}: {err}"));
    require(provider, UID).await
}

fn series_place(stored: &Event) -> Option<&str> {
    stored.locations.first().and_then(|l| l.name.as_deref())
}

/// The override of the occurrence that originally starts at `occurrence`, as JSON.
fn entry(stored: &Event, occurrence: &str) -> Value {
    let overrides = &stored
        .recurrence
        .as_ref()
        .expect("still a series")
        .overrides;
    match overrides.get(&occurrence.parse::<LocalDateTime>().unwrap()) {
        Some(RecurrenceOverride::Patch(patch)) => {
            serde_json::to_value(patch).expect("an override is JSON")
        }
        other => panic!("{occurrence} has an override of its own, got {other:?}"),
    }
}

/// The names of the places an override holds: its `locations` map, or the pointers into one.
fn place_in(entry: &Value) -> Vec<String> {
    let name = |location: &Value| {
        location
            .get("name")
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    if let Some(map) = entry.get("locations").and_then(Value::as_object) {
        return map.values().filter_map(name).collect();
    }
    entry
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| key.starts_with("locations/"))
        .filter_map(|(key, value)| {
            if key.ends_with("/name") {
                value.as_str().map(str::to_owned)
            } else {
                name(value)
            }
        })
        .collect()
}
