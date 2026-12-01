use std::collections::BTreeSet;

use serde_json::json;

use super::*;
use crate::{
    calendar::{
        Alert, Frequency, Location, OverrideBuilder, Participant, ParticipationStatus, Recurrence,
        RecurrenceRule, Trigger,
    },
    ids::{CalendarId, EventId, Uid},
    membership::Memberships,
};

fn amsterdam() -> TimeZoneId {
    TimeZoneId::iana("Europe/Amsterdam").unwrap()
}

fn at(text: &str) -> LocalDateTime {
    text.parse().unwrap()
}

fn series(start: CalendarDateTime) -> Event {
    let mut event = Event::new(
        EventId::try_from("e").unwrap(),
        Uid::new("u@example.com").unwrap(),
        Memberships::of_one(CalendarId::try_from("c").unwrap()),
        start,
    );
    event.title = "Standup".into();
    event.description = Some("Series notes".into());
    event.duration = "PT30M".parse().unwrap();
    event.participants = vec![Participant::attendee("bob@example.com")];
    event.recurrence = Some(Recurrence::from_rule(RecurrenceRule::new(Frequency::Daily)));
    event
}

fn with_override(mut event: Event, rid: &str, what: RecurrenceOverride) -> Event {
    event
        .recurrence
        .as_mut()
        .unwrap()
        .overrides
        .insert(at(rid), what);
    event
}

#[test]
fn every_field_the_builder_writes_is_read_back() {
    let master = series(CalendarDateTime::Zoned {
        local: at("2026-01-05T09:00:00"),
        zone: amsterdam(),
    });
    let mut declined = Participant::attendee("bob@example.com");
    declined.participation_status = ParticipationStatus::Declined;
    let moved = CalendarDateTime::Zoned {
        local: at("2026-01-06T14:00:00"),
        zone: TimeZoneId::iana("Europe/London").unwrap(),
    };
    let alerts = vec![Alert::display(Trigger::before_start(
        "PT5M".parse().unwrap(),
    ))];
    let categories: BTreeSet<String> = ["Red".to_owned()].into();
    let patch = OverrideBuilder::new()
        .start(&moved)
        .duration("PT1H".parse().unwrap())
        .title("Moved standup")
        .description("Own notes")
        .location_named("Room 2")
        .participants(std::slice::from_ref(&declined))
        .free_busy_status(&FreeBusyStatus::Free)
        .privacy(&Privacy::Private)
        .priority(1)
        .categories(&categories)
        .alerts(&alerts)
        .cancelled()
        .build()
        .unwrap();
    let event = with_override(master, "2026-01-06T09:00:00", patch);

    let read = event.overridden(&at("2026-01-06T09:00:00")).unwrap();
    assert_eq!(read.unread, Vec::<String>::new());
    let occurrence = read.event;
    assert_eq!(
        occurrence.recurrence_id,
        Some(CalendarDateTime::Zoned {
            local: at("2026-01-06T09:00:00"),
            zone: amsterdam(),
        })
    );
    assert_eq!(occurrence.recurrence, None);
    assert_eq!(occurrence.start, moved);
    assert_eq!(occurrence.duration, "PT1H".parse().unwrap());
    assert_eq!(occurrence.title, "Moved standup");
    assert_eq!(occurrence.description.as_deref(), Some("Own notes"));
    assert_eq!(occurrence.locations, [Location::named("Room 2")]);
    assert_eq!(occurrence.participants, [declined]);
    assert_eq!(occurrence.free_busy_status, FreeBusyStatus::Free);
    assert_eq!(occurrence.privacy, Privacy::Private);
    assert_eq!(occurrence.priority, 1);
    assert_eq!(occurrence.categories, categories);
    assert_eq!(occurrence.alerts, alerts);
    assert_eq!(occurrence.status, EventStatus::Cancelled);
}

#[test]
fn what_the_override_does_not_set_follows_the_series() {
    let master = series(CalendarDateTime::Zoned {
        local: at("2026-01-05T09:00:00"),
        zone: amsterdam(),
    });
    let patch = OverrideBuilder::new().title("Renamed").build().unwrap();
    let event = with_override(master.clone(), "2026-01-07T09:00:00", patch);
    let occurrence = event.overridden(&at("2026-01-07T09:00:00")).unwrap().event;
    assert_eq!(
        occurrence.start,
        CalendarDateTime::Zoned {
            local: at("2026-01-07T09:00:00"),
            zone: amsterdam(),
        },
        "an override that does not move keeps its slot"
    );
    assert_eq!(occurrence.description, master.description);
    assert_eq!(occurrence.participants, master.participants);
    assert_eq!(occurrence.duration, master.duration);
}

#[test]
fn an_all_day_occurrence_moves_to_a_date() {
    let day = |d| CalendarDateTime::Date(CalendarDate::new(2026, 1, d).unwrap());
    let patch = OverrideBuilder::new().start(&day(9)).build().unwrap();
    let event = with_override(series(day(5)), "2026-01-07T00:00:00", patch);
    let occurrence = event.overridden(&at("2026-01-07T00:00:00")).unwrap().event;
    assert_eq!(occurrence.start, day(9));
    assert_eq!(occurrence.recurrence_id, Some(day(7)));
}

#[test]
fn a_floating_override_and_a_zone_change_alone_are_read() {
    let master = series(CalendarDateTime::Floating(at("2026-01-05T09:00:00")));
    let patch = PatchObject::new([("timeZone".to_owned(), json!("Europe/Amsterdam"))]).unwrap();
    let event = with_override(
        master,
        "2026-01-06T09:00:00",
        RecurrenceOverride::Patch(patch),
    );
    let occurrence = event.overridden(&at("2026-01-06T09:00:00")).unwrap();
    assert_eq!(occurrence.unread, Vec::<String>::new());
    assert_eq!(
        occurrence.event.start,
        CalendarDateTime::Zoned {
            local: at("2026-01-06T09:00:00"),
            zone: amsterdam(),
        }
    );
}

#[test]
fn a_path_it_cannot_apply_is_named_not_guessed() {
    let master = series(CalendarDateTime::Floating(at("2026-01-05T09:00:00")));
    let patch = PatchObject::new([
        (
            "participants/p1/participationStatus".to_owned(),
            json!("declined"),
        ),
        ("duration".to_owned(), json!(17)),
        ("description".to_owned(), json!(null)),
    ])
    .unwrap();
    let event = with_override(
        master,
        "2026-01-06T09:00:00",
        RecurrenceOverride::Patch(patch),
    );
    let read = event.overridden(&at("2026-01-06T09:00:00")).unwrap();
    assert_eq!(
        read.unread,
        ["duration", "participants/p1/participationStatus"]
    );
    assert_eq!(
        read.event.description, None,
        "null removes the series' notes"
    );
}

#[test]
fn an_exclusion_or_no_override_is_no_occurrence() {
    let master = series(CalendarDateTime::Floating(at("2026-01-05T09:00:00")));
    let event = with_override(master, "2026-01-06T09:00:00", RecurrenceOverride::Excluded);
    assert!(event.overridden(&at("2026-01-06T09:00:00")).is_none());
    assert!(event.overridden(&at("2026-01-07T09:00:00")).is_none());
}

#[test]
fn parties_and_reminders_read_back_in_the_order_they_were_written() {
    // A JSON object iterates by key, so unpadded ids would give p1, p10, p11, p2.
    let master = series(CalendarDateTime::Floating(at("2026-01-05T09:00:00")));
    let people: Vec<Participant> = (1..=12)
        .map(|n| Participant::attendee(format!("p{n}@example.com")))
        .collect();
    let alerts: Vec<Alert> = (1..=11)
        .map(|n| Alert::display(Trigger::before_start(format!("PT{n}M").parse().unwrap())))
        .collect();
    let patch = OverrideBuilder::new()
        .participants(&people)
        .alerts(&alerts)
        .build()
        .unwrap();
    let event = with_override(master, "2026-01-06T09:00:00", patch);
    let read = event.overridden(&at("2026-01-06T09:00:00")).unwrap();
    assert_eq!(read.event.participants, people);
    assert_eq!(read.event.alerts, alerts);
}
