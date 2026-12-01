//! A Microsoft 365 calendar, read through this adapter, written as iCalendar and read back,
//! is the same calendar: every field both sides carry agrees. The fixtures are real Graph
//! answers (a Teams series an invitee holds, a series its organizer holds, and single events of
//! each kind), captured with this adapter's own `Prefer` headers and scrubbed.

use engine_core::{
    calendar::{Event, EventStatus, Privacy, RecurrenceOverride},
    ids::{AccountId, CalendarId, EventId},
    sync::SyncUpdate,
    time::{CalendarDateTime, Horizon},
};
use engine_ical::{fidelity::differences, parse_calendar_object, serialize_event};
use engine_provider::CalendarSync;

use crate::{
    GraphCalendarProvider,
    test_support::{fake_client, json},
};

const DELTA: &str = include_str!("../tests/fixtures/calendar/export/delta.json");
const TEAMS: &str = include_str!("../tests/fixtures/calendar/export/reread_teams.json");
const ORGANIZER: &str = include_str!("../tests/fixtures/calendar/export/reread_organizer.json");

async fn events() -> Vec<Event> {
    let client = fake_client(vec![
        ("calendarView/delta", json(DELTA)),
        ("AAMkAGZpeHR1cmUteams0AAA=?$select", json(TEAMS)),
        ("AAMkAGZpeHR1cmUorganizer4AAA=?$select", json(ORGANIZER)),
    ]);
    let provider = GraphCalendarProvider::new(
        client,
        engine_core::time::TimeZoneId::iana("Europe/Amsterdam").unwrap(),
    );
    let window = Horizon::new(
        "2010-01-01T00:00:00Z".parse().unwrap(),
        "2040-01-01T00:00:00Z".parse().unwrap(),
    )
    .unwrap();
    let synced = provider
        .sync_events(
            &AccountId::try_from("acct").unwrap(),
            &CalendarId::try_from("calendar-1").unwrap(),
            None,
            window,
        )
        .await
        .unwrap();
    let SyncUpdate::Snapshot { objects, .. } = synced.update else {
        panic!("a first pass is a snapshot");
    };
    objects
}

#[tokio::test]
async fn every_event_reads_back_from_its_icalendar_as_it_was() {
    let events = events().await;
    assert_eq!(events.len(), 9, "two series and seven single events");
    for event in &events {
        let written = serialize_event(event, "2026-11-30T12:00:00Z".parse().unwrap()).unwrap();
        let read = parse_calendar_object(
            written.ical.as_str(),
            EventId::try_from("/cal/x.ics").unwrap(),
            CalendarId::try_from("/cal/").unwrap(),
        )
        .unwrap();
        assert_eq!(
            differences(event, &read),
            Vec::<String>::new(),
            "{}",
            event.title
        );
        let expected_left_out: &[&str] = if event.locations.len() > 1 {
            &["locations"]
        } else {
            &[]
        };
        assert_eq!(written.left_out, expected_left_out, "{}", event.title);
    }
}

/// The fixtures hold the shapes a migration has to carry, so the round trip above is not
/// passing over empty fields.
#[tokio::test]
async fn the_fixtures_hold_every_shape_worth_carrying() {
    let events = events().await;
    let find = |title: &str| events.iter().find(|e| e.title == title).unwrap();
    let teams = find("Fixture: teams series");
    assert!(
        matches!(
            &teams.start,
            CalendarDateTime::Zoned { zone, .. } if zone.as_str() == "Europe/Berlin"
        ),
        "read in its Windows authoring zone"
    );
    let organized = find("Fixture: organizer series");
    assert!(
        organized
            .recurrence
            .as_ref()
            .unwrap()
            .overrides
            .values()
            .any(|o| matches!(o, RecurrenceOverride::Excluded)),
        "an occurrence the organizer removed"
    );
    let edited = teams
        .recurrence
        .as_ref()
        .unwrap()
        .overrides
        .keys()
        .filter_map(|rid| teams.overridden(rid))
        .collect::<Vec<_>>();
    assert_ne!(edited.len(), 0);
    assert!(
        edited
            .iter()
            .all(|o| !o.event.participants.is_empty() && o.unread.is_empty())
    );
    assert_ne!(teams.conferences.len(), 0);
    assert!(teams.participants.len() > 2);
    assert_ne!(organized.alerts.len(), 0);
    assert_eq!(find("Fixture: private").privacy, Privacy::Private);
    assert_eq!(find("Fixture: high").priority, 1);
    assert!(find("Fixture: allday").is_all_day());
    assert_eq!(find("Fixture: cancelled").status, EventStatus::Cancelled);
    assert_eq!(
        find("Fixture: multiloc").locations.len(),
        1,
        "the room, without the Teams placeholder Exchange lists beside it"
    );
}
