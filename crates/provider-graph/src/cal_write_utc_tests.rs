//! A series read in UTC for want of its zone ([`crate::cal_utc`]) is written back only for what
//! UTC does not change: a time or a rule written for it would put UTC into the user's series.

use engine_core::{
    calendar::{Frequency, RecurrenceRule},
    error::FailureClass,
    time::{CalendarDateTime, TimeZoneId},
};
use engine_provider::{DraftRecurrence, EventEdit, EventPatch, PatchTarget};

use super::{
    patch_event,
    tests::{base_event, stamp},
};
use crate::test_support::fake_client_fallible;

fn read_in_utc() -> engine_core::calendar::Event {
    let mut event = base_event();
    event.start = CalendarDateTime::Zoned {
        local: "2026-08-03T09:00:00".parse().unwrap(),
        zone: TimeZoneId::utc(),
    };
    event.source_zone = Some(TimeZoneId::custom("tzone://Microsoft/Custom").unwrap());
    event
}

fn utc(local: &str) -> CalendarDateTime {
    CalendarDateTime::Zoned {
        local: local.parse().unwrap(),
        zone: TimeZoneId::utc(),
    }
}

#[tokio::test]
async fn a_time_or_a_rule_of_a_series_read_in_utc_is_refused_before_anything_is_sent() {
    let base = read_in_utc();
    let client = fake_client_fallible(vec![]);
    for patch in [
        EventPatch::new(stamp()).start(utc("2026-08-03T10:00:00")),
        EventPatch::new(stamp()).end(utc("2026-08-03T11:00:00")),
        EventPatch::new(stamp())
            .recurrence(DraftRecurrence::new(RecurrenceRule::new(Frequency::Daily))),
        EventPatch::new(stamp()).clear_recurrence(),
    ] {
        let edit = EventEdit::new(&base, PatchTarget::Series, patch);
        let err = patch_event(&client, &base, &edit).await.unwrap_err();
        assert_eq!(err.class(), FailureClass::InvalidState);
    }
}

#[tokio::test]
async fn the_other_edits_of_a_series_read_in_utc_go_through() {
    let base = read_in_utc();
    let client = fake_client_fallible(vec![("/events/evt-1", Ok(serde_json::Value::Null))]);
    let edit = EventEdit::new(
        &base,
        PatchTarget::Series,
        EventPatch::new(stamp())
            .summary("Renamed")
            .description("Notes"),
    );
    patch_event(&client, &base, &edit).await.unwrap();
}
