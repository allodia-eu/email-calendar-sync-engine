//! Gated live checks that a place can be given to an event that has none, against Stalwart.
//!
//! JSCalendar keeps an event's places in a `locations` map, and a PatchObject pointer may address
//! only what already exists (RFC 8620 §5.3). An event created without a place has no map, so
//! `locations/<id>` is refused as an `invalidPatch`; the whole map has to be assigned. The fake
//! executor accepts either shape, so only a server can say which one lands. Skips with no
//! `STALWART_HTTP_ADDR`.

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
    let uid = "live-jmap-first-location@test.local";
    pre_clean(&provider, uid).await;
    let mut weekly = RecurrenceRule::new(Frequency::Weekly);
    weekly.bound = RecurrenceBound::Count(NonZeroU32::new(6).unwrap());
    provider
        .create_event(
            &account(),
            &EventDraft::new(
                calendar(&provider).await,
                Uid::new(uid).unwrap(),
                "Live JMAP first location probe",
                amsterdam(SERIES_START),
                amsterdam("2026-09-07T10:00:00"),
                stamp(),
            )
            .repeating(DraftRecurrence::new(weekly)),
        )
        .await
        .expect("create a recurring event without a place");

    let edit =
        |base: &Event, target: PatchTarget, patch: EventPatch| EventEdit::new(base, target, patch);
    let one = |start: &str| PatchTarget::Instance(Occurrence::starting(amsterdam(start)));

    // A place for one occurrence, while the series has no override yet.
    let base = require(&provider, uid).await;
    provider
        .patch_event(
            &account(),
            &base,
            &edit(
                &base,
                one(PLACED),
                EventPatch::new(stamp()).location("Room 7"),
            ),
        )
        .await
        .expect("a first place for one occurrence lands");

    // A place for an occurrence that already has an override of its own.
    let base = require(&provider, uid).await;
    provider
        .patch_event(
            &account(),
            &base,
            &edit(
                &base,
                one(MOVED),
                EventPatch::new(stamp())
                    .start(amsterdam("2026-09-21T11:00:00"))
                    .end(amsterdam("2026-09-21T11:30:00")),
            ),
        )
        .await
        .expect("move another occurrence");
    let base = require(&provider, uid).await;
    provider
        .patch_event(
            &account(),
            &base,
            &edit(
                &base,
                one(MOVED),
                EventPatch::new(stamp()).location("Room 8"),
            ),
        )
        .await
        .expect("a first place inside an existing override lands");

    // A place for the whole series, which has none of its own.
    let base = require(&provider, uid).await;
    provider
        .patch_event(
            &account(),
            &base,
            &edit(
                &base,
                PatchTarget::Series,
                EventPatch::new(stamp()).location("Room 9"),
            ),
        )
        .await
        .expect("a first place for the series lands");

    // Then the occurrence's own place again, now the series has one: renamed in its override,
    // the series' place left alone.
    let base = require(&provider, uid).await;
    provider
        .patch_event(
            &account(),
            &base,
            &edit(
                &base,
                one(PLACED),
                EventPatch::new(stamp()).location("Room 7b"),
            ),
        )
        .await
        .expect("the occurrence's own place is renamed");

    let stored = require(&provider, uid).await;
    assert_eq!(
        stored.locations.first().and_then(|l| l.name.as_deref()),
        Some("Room 9"),
        "the series reads its place back, untouched by the occurrence's rename"
    );
    let overrides = &stored
        .recurrence
        .as_ref()
        .expect("still a series")
        .overrides;
    let entry =
        |occurrence: &str| match overrides.get(&occurrence.parse::<LocalDateTime>().unwrap()) {
            Some(RecurrenceOverride::Patch(patch)) => {
                serde_json::to_value(patch).expect("an override is JSON")
            }
            other => panic!("{occurrence} has an override of its own, got {other:?}"),
        };
    let placed = entry(PLACED);
    assert_eq!(
        place_in(&placed),
        vec!["Room 7b".to_owned()],
        "the occurrence holds one place of its own, renamed: {placed}"
    );
    let moved = entry(MOVED);
    assert_eq!(place_in(&moved), vec!["Room 8".to_owned()], "{moved}");
    assert_eq!(
        moved.get("start").and_then(serde_json::Value::as_str),
        Some("2026-09-21T11:00:00"),
        "the moved occurrence keeps its move: {moved}"
    );

    provider
        .delete_event(&account(), None, &EventDeletion::of(&stored))
        .await
        .expect("delete the probe series");
}

/// The names of the places an override holds: its `locations` map, or the pointers into one.
fn place_in(entry: &serde_json::Value) -> Vec<String> {
    let name = |location: &serde_json::Value| {
        location
            .get("name")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    };
    if let Some(map) = entry
        .get("locations")
        .and_then(serde_json::Value::as_object)
    {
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
