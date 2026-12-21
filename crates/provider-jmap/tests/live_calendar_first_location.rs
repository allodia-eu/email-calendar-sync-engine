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

    let edit = |base: &Event, target: PatchTarget, patch: EventPatch| {
        EventEdit::new(base, target, patch)
    };
    let one = |start: &str| PatchTarget::Instance(Occurrence::starting(amsterdam(start)));

    // A place for one occurrence, while the series has no override yet.
    let base = require(&provider, uid).await;
    provider
        .patch_event(
            &account(),
            &base,
            &edit(&base, one(PLACED), EventPatch::new(stamp()).location("Room 7")),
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
            &edit(&base, one(MOVED), EventPatch::new(stamp()).location("Room 8")),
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

    let stored = require(&provider, uid).await;
    assert_eq!(
        stored.locations.first().and_then(|l| l.name.as_deref()),
        Some("Room 9"),
        "the series reads its place back"
    );
    let overrides = &stored.recurrence.as_ref().expect("still a series").overrides;
    let place = |occurrence: &str| match overrides.get(&occurrence.parse::<LocalDateTime>().unwrap())
    {
        Some(RecurrenceOverride::Patch(patch)) => serde_json::to_string(patch).ok(),
        _ => None,
    };
    let placed = place(PLACED).expect("the placed occurrence has its override");
    assert!(placed.contains("Room 7"), "the occurrence keeps its own place: {placed}");
    let moved = place(MOVED).expect("the moved occurrence has its override");
    assert!(moved.contains("Room 8"), "the moved occurrence has its place: {moved}");
    assert!(
        moved.contains("2026-09-21T11:00:00"),
        "and keeps its move: {moved}"
    );

    provider
        .delete_event(&account(), None, &EventDeletion::of(&stored))
        .await
        .expect("delete the probe series");
}
