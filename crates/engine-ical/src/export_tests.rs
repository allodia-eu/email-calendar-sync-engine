use std::num::NonZeroU32;

use engine_core::{
    calendar::{
        Alert, Conference, ConferenceKey, ConferenceOrigin, ConferenceService, ConferenceUri,
        EntryPoint, EventStatus, FreeBusyStatus, Frequency, Location, NDay, NativeState,
        OverrideBuilder, Participant, ParticipantKind, ParticipantRole, ParticipationStatus,
        Privacy, Recurrence, RecurrenceBound, RecurrenceRule, Trigger, Weekday,
    },
    ids::{CalendarId, EventId, Uid},
    membership::Memberships,
    time::{CalendarDate, CalendarDateTime, LocalDateTime, TimeZoneId},
};

use super::*;
use crate::{fidelity::differences, parse_calendar_object};

pub(super) fn amsterdam(local: &str) -> CalendarDateTime {
    CalendarDateTime::Zoned {
        local: local.parse().unwrap(),
        zone: TimeZoneId::iana("Europe/Amsterdam").unwrap(),
    }
}

pub(super) fn at(text: &str) -> LocalDateTime {
    text.parse().unwrap()
}

pub(super) fn now() -> UtcDateTime {
    "2026-11-30T12:00:00Z".parse().unwrap()
}

pub(super) fn event(start: CalendarDateTime) -> Event {
    let mut event = Event::new(
        EventId::try_from("graph-id").unwrap(),
        Uid::new("export-1@example.com").unwrap(),
        Memberships::of_one(CalendarId::try_from("cal").unwrap()),
        start,
    );
    event.title = "Planning, part 2; final".into();
    event.duration = "PT1H".parse().unwrap();
    event.created = Some("2026-01-01T08:00:00Z".parse().unwrap());
    event.updated = Some("2026-01-02T09:30:00Z".parse().unwrap());
    event
}

fn person(email: &str, role: ParticipantRole, status: ParticipationStatus) -> Participant {
    let mut person = Participant::attendee(email);
    person.name = Some(format!("Name of {email}"));
    person.roles = [role].into_iter().collect();
    person.participation_status = status;
    person
}

pub(super) fn organizer() -> Participant {
    let mut organizer = person(
        "organizer@example.com",
        ParticipantRole::Owner,
        ParticipationStatus::Accepted,
    );
    organizer.expect_reply = false;
    organizer
}

fn teams() -> Conference {
    Conference {
        key: ConferenceKey::new("teams"),
        service: Some(ConferenceService::Teams),
        origin: ConferenceOrigin::Native {
            state: NativeState::Ready,
            removable: true,
        },
        entry_points: vec![EntryPoint::at(
            ConferenceUri::parse("https://teams.microsoft.com/l/meetup-join/19%3ameeting_x/0")
                .unwrap(),
        )],
        label: None,
        meeting_id: None,
        notes: None,
    }
}

/// A weekly meeting with everything an Outlook series can hold: parties in each role, a
/// reminder, a Teams meeting, and one occurrence moved and answered differently, one removed
/// and one called off.
fn meeting() -> Event {
    let mut meeting = event(amsterdam("2026-01-05T09:30:00"));
    meeting.description = Some("Agenda:\n1. Figures\n2. Plans".into());
    meeting.locations = vec![Location::named("Room 2.14")];
    meeting.privacy = Privacy::Private;
    meeting.priority = 1;
    meeting.categories = ["Red category".to_owned(), "Work".to_owned()].into();
    meeting.alerts = vec![Alert::display(Trigger::before_start(
        "PT15M".parse().unwrap(),
    ))];
    let mut room = person(
        "room@example.com",
        ParticipantRole::Attendee,
        ParticipationStatus::Accepted,
    );
    room.kind = Some(ParticipantKind::Resource);
    meeting.participants = vec![
        organizer(),
        person(
            "guest@example.com",
            ParticipantRole::Attendee,
            ParticipationStatus::Accepted,
        ),
        person(
            "optional@example.com",
            ParticipantRole::Optional,
            ParticipationStatus::Tentative,
        ),
        room,
    ];
    meeting.conferences = vec![teams()];
    let mut rule = RecurrenceRule::new(Frequency::Weekly);
    rule.by_day = vec![NDay {
        day: Weekday::Mo,
        nth_of_period: None,
    }];
    rule.bound = RecurrenceBound::Until(at("2026-03-30T23:59:59"));
    let mut recurrence = Recurrence::from_rule(rule);
    let mut declined = meeting.participants.clone();
    declined[1].participation_status = ParticipationStatus::Declined;
    recurrence.overrides.insert(
        at("2026-01-12T09:30:00"),
        OverrideBuilder::new()
            .start(&amsterdam("2026-01-13T14:00:00"))
            .duration("PT30M".parse().unwrap())
            .title("Planning (moved)")
            .participants(&declined)
            .free_busy_status(&FreeBusyStatus::Free)
            .build()
            .unwrap(),
    );
    recurrence
        .overrides
        .insert(at("2026-01-19T09:30:00"), RecurrenceOverride::Excluded);
    recurrence.overrides.insert(
        at("2026-01-26T09:30:00"),
        OverrideBuilder::new().cancelled().build().unwrap(),
    );
    meeting.recurrence = Some(recurrence);
    meeting
}

pub(super) fn read_back(ical: &RawIcal) -> Event {
    parse_calendar_object(
        ical.as_str(),
        EventId::try_from("/cal/export-1.ics").unwrap(),
        CalendarId::try_from("/cal/").unwrap(),
    )
    .unwrap()
}

#[test]
fn a_meeting_reads_back_as_it_was_written() {
    let meeting = meeting();
    let written = serialize_event(&meeting, now()).unwrap();
    assert_eq!(written.left_out, Vec::<String>::new());
    let read = read_back(&written.ical);
    assert_eq!(differences(&meeting, &read), Vec::<String>::new());
    assert_eq!(read.recurrence.as_ref().unwrap().overrides.len(), 3);
}

#[test]
fn the_document_names_each_zone_once_and_states_the_series_in_utc() {
    let text = serialize_event(&meeting(), now()).unwrap().ical;
    let text = text.as_str();
    assert_eq!(text.matches("BEGIN:VTIMEZONE").count(), 1, "{text}");
    assert!(text.contains("TZID:Europe/Amsterdam\r\n"), "{text}");
    assert!(
        text.contains("RRULE:FREQ=WEEKLY;UNTIL=20260330T215959Z;BYDAY=MO\r\n"),
        "{text}"
    );
    assert!(
        text.contains("EXDATE;TZID=Europe/Amsterdam:20260119T093000\r\n"),
        "{text}"
    );
    assert!(
        !text.contains("RDATE"),
        "every override names a rule's occurrence: {text}"
    );
    assert!(text.contains("DTSTAMP:20260102T093000Z\r\n"), "{text}");
    assert!(text.contains("CLASS:PRIVATE\r\n"), "{text}");
    assert!(text.contains("PRIORITY:1\r\n"), "{text}");
    assert!(text.contains("TRIGGER:-PT15M\r\n"), "{text}");
    assert!(text.contains("CONFERENCE;VALUE=URI"), "{text}");
}

#[test]
fn an_override_restates_what_it_shares_with_the_series() {
    let text = serialize_event(&meeting(), now())
        .unwrap()
        .ical
        .as_str()
        .replace("\r\n ", "");
    let moved = text
        .split("BEGIN:VEVENT")
        .find(|vevent| vevent.contains("RECURRENCE-ID;TZID=Europe/Amsterdam:20260112T093000"))
        .unwrap();
    for property in [
        "ORGANIZER",
        "ATTENDEE",
        "LOCATION:Room 2.14",
        "BEGIN:VALARM",
        "CLASS:PRIVATE",
    ] {
        assert!(moved.contains(property), "{property} missing: {moved}");
    }
    assert!(moved.contains("PARTSTAT=DECLINED"), "{moved}");
    assert!(moved.contains("TRANSP:TRANSPARENT"), "{moved}");
    assert!(
        moved.contains("DTSTART;TZID=Europe/Amsterdam:20260113T140000"),
        "{moved}"
    );
}

#[test]
fn the_same_event_writes_the_same_bytes() {
    let first = serialize_event(&meeting(), now()).unwrap();
    let later = serialize_event(&meeting(), "2027-01-01T00:00:00Z".parse().unwrap()).unwrap();
    assert_eq!(first, later);
    let mut undated = meeting();
    undated.created = None;
    undated.updated = None;
    let text = serialize_event(&undated, now()).unwrap().ical;
    assert!(text.as_str().contains("DTSTAMP:20261130T120000Z\r\n"));
}

#[test]
fn all_day_and_floating_events_keep_their_form_and_name_no_zone() {
    let day = |d| CalendarDateTime::Date(CalendarDate::new(2026, 7, d).unwrap());
    let mut holiday = event(day(1));
    holiday.duration = "P2D".parse().unwrap();
    holiday.free_busy_status = FreeBusyStatus::Free;
    let mut floating = event(CalendarDateTime::Floating(at("2026-07-01T07:00:00")));
    floating.status = EventStatus::Tentative;
    let mut utc = event(CalendarDateTime::utc(at("2026-07-01T07:00:00")));
    utc.privacy = Privacy::Secret;
    for each in [holiday, floating, utc] {
        let written = serialize_event(&each, now()).unwrap();
        assert!(
            !written.ical.as_str().contains("VTIMEZONE"),
            "{}",
            written.ical.as_str()
        );
        assert_eq!(
            differences(&each, &read_back(&written.ical)),
            Vec::<String>::new()
        );
    }
}

#[test]
fn an_added_occurrence_is_an_rdate_and_the_series_reads_it_back() {
    let mut series = event(amsterdam("2026-01-05T09:30:00"));
    let mut rule = RecurrenceRule::new(Frequency::Daily);
    rule.bound = RecurrenceBound::Count(NonZeroU32::new(3).unwrap());
    let mut recurrence = Recurrence::from_rule(rule);
    recurrence.overrides.insert(
        at("2026-01-10T15:00:00"),
        OverrideBuilder::new().title("Extra").build().unwrap(),
    );
    series.recurrence = Some(recurrence);
    let written = serialize_event(&series, now()).unwrap();
    assert!(
        written
            .ical
            .as_str()
            .contains("RDATE;TZID=Europe/Amsterdam:20260110T150000\r\n"),
        "{}",
        written.ical.as_str()
    );
    assert_eq!(
        differences(&series, &read_back(&written.ical)),
        Vec::<String>::new()
    );
}

#[test]
fn what_icalendar_cannot_carry_is_named() {
    let mut event = meeting();
    event.keywords = ["tag".to_owned()].into();
    event.use_default_alerts = true;
    event.locations.push(Location::named("Room 3"));
    event.participants.push(Participant {
        email: None,
        ..person(
            "x@example.com",
            ParticipantRole::Attendee,
            ParticipationStatus::Accepted,
        )
    });
    event.alerts.push(Alert {
        action: engine_core::calendar::AlertAction::Email,
        ..event.alerts[0].clone()
    });
    let patch = engine_core::patch::PatchObject::new([(
        "participants/p2/participationStatus".to_owned(),
        serde_json::json!("declined"),
    )])
    .unwrap();
    event
        .recurrence
        .as_mut()
        .unwrap()
        .overrides
        .insert(at("2026-02-02T09:30:00"), RecurrenceOverride::Patch(patch));
    let written = serialize_event(&event, now()).unwrap();
    let left_out = written.left_out;
    for path in [
        "keywords",
        "locations",
        "participants",
        "useDefaultAlerts",
        "alerts",
        "recurrenceOverrides/2026-02-02T09:30:00/participants/participationStatus",
    ] {
        assert!(left_out.iter().any(|p| p == path), "{path}: {left_out:?}");
    }
    // The moved occurrence inherits all four from the series, which names them once.
    for field in ["locations", "participants", "useDefaultAlerts", "alerts"] {
        let moved = format!("recurrenceOverrides/2026-01-12T09:30:00/{field}");
        assert!(left_out.iter().any(|p| p == field), "{field}: {left_out:?}");
        assert!(!left_out.contains(&moved), "{moved}: {left_out:?}");
    }
    assert!(
        written
            .ical
            .as_str()
            .contains("LOCATION:Room 2.14\\; Room 3\r\n"),
        "{}",
        written.ical.as_str()
    );
}

#[test]
fn a_zone_the_tzdb_lacks_cannot_be_written() {
    let custom = event(CalendarDateTime::Zoned {
        local: at("2026-01-05T09:30:00"),
        zone: TimeZoneId::custom("tzone://Microsoft/Custom").unwrap(),
    });
    assert!(serialize_event(&custom, now()).is_err());
}

#[test]
fn an_event_read_from_icalendar_keeps_its_own_bytes() {
    let source = serialize_event(&meeting(), now()).unwrap().ical;
    let mut read = read_back(&source);
    read.title = "Changed in the projection only".into();
    let document = ical_document(&read, now()).unwrap();
    assert_eq!(document.ical, source);
    assert_eq!(document.left_out, Vec::<String>::new());
    read.raw_ical = None;
    assert_ne!(ical_document(&read, now()).unwrap().ical, source);
}

#[test]
fn an_unread_patch_path_names_fields_never_content() {
    let mut event = meeting();
    let patch = engine_core::patch::PatchObject::new([
        (
            "categories/CANARY-category".to_owned(),
            serde_json::json!(true),
        ),
        (
            "participants/CANARY-id/participationStatus".to_owned(),
            serde_json::json!("declined"),
        ),
        ("alerts/CANARY-id".to_owned(), serde_json::json!(null)),
        (
            "keywords/CANARY-keyword".to_owned(),
            serde_json::json!(true),
        ),
    ])
    .unwrap();
    event
        .recurrence
        .as_mut()
        .unwrap()
        .overrides
        .insert(at("2026-02-02T09:30:00"), RecurrenceOverride::Patch(patch));
    let left_out = serialize_event(&event, now()).unwrap().left_out;
    assert!(
        left_out.iter().all(|path| !path.contains("CANARY")),
        "{left_out:?}"
    );
    for path in [
        "categories",
        "participants/participationStatus",
        "alerts",
        "keywords",
    ] {
        let named = format!("recurrenceOverrides/2026-02-02T09:30:00/{path}");
        assert!(left_out.contains(&named), "{named}: {left_out:?}");
    }
}

#[test]
fn an_occurrence_with_its_reminders_off_reads_back_off() {
    // An override restates its instance (RFC 5545 §3.8.4.4): no `VALARM` is no reminder, not
    // "the series'".
    let mut event = meeting();
    let recurrence = event.recurrence.as_mut().unwrap();
    recurrence.overrides.insert(
        at("2026-02-02T09:30:00"),
        OverrideBuilder::new()
            .alerts(&[])
            .participants(&[])
            .privacy(&Privacy::Public)
            .priority(0)
            .categories(&std::collections::BTreeSet::new())
            .build()
            .unwrap(),
    );
    let written = serialize_event(&event, now()).unwrap();
    let read = read_back(&written.ical);
    assert_eq!(differences(&event, &read), Vec::<String>::new());
    let occurrence = read.overridden(&at("2026-02-02T09:30:00")).unwrap().event;
    assert_eq!(occurrence.alerts, []);
    assert_eq!(occurrence.participants, []);
    assert_eq!(occurrence.privacy, Privacy::Public);
    assert_eq!(occurrence.priority, 0);
    assert_eq!(occurrence.categories, std::collections::BTreeSet::new());
    // And one that changes nothing stays an empty patch.
    let unchanged = read.overridden(&at("2026-01-26T09:30:00")).unwrap();
    assert_eq!(unchanged.event.alerts, read.alerts);
}

#[test]
fn a_changed_order_of_parties_is_a_difference() {
    let event = meeting();
    let mut reordered = event.clone();
    reordered.participants.reverse();
    assert!(differences(&event, &reordered).contains(&"participants".to_owned()));
    let mut alerts = event.clone();
    alerts.alerts = vec![
        Alert::display(Trigger::before_start("PT5M".parse().unwrap())),
        Alert::display(Trigger::before_start("PT1H".parse().unwrap())),
    ];
    let mut flipped = alerts.clone();
    flipped.alerts.reverse();
    assert!(differences(&alerts, &flipped).contains(&"alerts".to_owned()));
}

#[test]
fn preserved_bytes_lose_their_method_and_nothing_else() {
    let source = serialize_event(&meeting(), now()).unwrap().ical;
    let invitation =
        source
            .as_str()
            .replacen("VERSION:2.0\r\n", "VERSION:2.0\r\nMETHOD:REQUEST\r\n", 1);
    let mut read = read_back(&RawIcal::new(invitation));
    assert!(read.raw_ical.as_ref().unwrap().as_str().contains("METHOD"));
    let document = ical_document(&read, now()).unwrap();
    assert_eq!(document.ical, source);
    read.raw_ical = Some(RawIcal::new("not a calendar"));
    assert_eq!(
        ical_document(&read, now()).unwrap().ical.as_str(),
        "not a calendar"
    );
}
