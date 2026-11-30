//! Offline calendar-normalization tests, driven by the captured (scrubbed) calendar
//! fixtures under `tests/fixtures/calendar/`.

use engine_core::calendar::{
    ConferenceOrigin, ConferenceService, ConferenceUri, DetectedIn, EventStatus, FreeBusyStatus,
    Frequency, ParticipantRole, ParticipationStatus, RecurrenceBound, RecurrenceOverride,
};
use serde_json::Value;

use super::*;

const CALENDARS: &str = include_str!("../tests/fixtures/calendar/calendars.json");
/// Four calendars another account shared with this one, one per role, as its `calendarList`
/// returned them (`live_calendar_roles.rs`, which also records what each role really allowed).
const SHARED_ROLES: &str = include_str!("../tests/fixtures/calendar/calendars_shared_roles.json");
const SINGLE: &str = include_str!("../tests/fixtures/calendar/event_single.json");
const RECURRING: &str = include_str!("../tests/fixtures/calendar/event_recurring_master.json");
const ALLDAY: &str = include_str!("../tests/fixtures/calendar/event_allday.json");
const MEET: &str = include_str!("../tests/fixtures/calendar/event_meet.json");
const ORGANIZER_DECLINED: &str =
    include_str!("../tests/fixtures/calendar/event_organizer_declined.json");
const INVITATION_ANSWERED: &str =
    include_str!("../tests/fixtures/calendar/event_invitation_answered.json");

fn calendar() -> CalendarId {
    CalendarId::try_from("primary").unwrap()
}

fn event(fixture: &str) -> Event {
    event_from_json(&serde_json::from_str(fixture).unwrap(), &calendar(), None).unwrap()
}

#[test]
fn calendar_list_maps_primary_and_reader_roles() {
    let doc: Value = serde_json::from_str(CALENDARS).unwrap();
    let calendars: Vec<Calendar> = doc["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| calendar_from_json(c).unwrap())
        .collect();
    assert_eq!(calendars.len(), 2);
    let primary = calendars.iter().find(|c| c.is_default).unwrap();
    assert_eq!(primary.color.as_deref(), Some("#9fe1e7"));
    assert!(primary.access.may_write); // owner
    assert!(primary.owner.is_some()); // the primary id is the account address
    assert_eq!(
        primary.time_zone.as_ref().unwrap().as_str(),
        "Europe/Amsterdam"
    );
    // The holiday calendar is a read-only subscription.
    let holiday = calendars.iter().find(|c| !c.is_default).unwrap();
    assert!(!holiday.access.may_write);
    assert!(holiday.owner.is_none());
}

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

#[test]
fn each_access_role_maps_to_the_grant_it_names() {
    let owner = access_role(Some("owner"));
    assert!(owner.may_read && owner.may_write && owner.may_share && owner.may_delete);

    // A writer edits events but does not own the calendar: it cannot re-share or delete it.
    // `writerWithoutPrivateAccess` differs only in hidden private-event details.
    for role in ["writer", "writerWithoutPrivateAccess"] {
        let writer = access_role(Some(role));
        assert!(
            writer.may_read && writer.may_write && writer.may_rsvp,
            "{role}"
        );
        assert!(!writer.may_share && !writer.may_delete, "{role}");
    }

    let reader = access_role(Some("reader"));
    assert!(reader.may_read && !reader.may_write);

    // The privacy-relevant one: busy times, never the events themselves.
    let free_busy = access_role(Some("freeBusyReader"));
    assert!(!free_busy.may_read && free_busy.may_read_free_busy);
    assert!(!free_busy.may_write && !free_busy.may_rsvp);

    // Absent or unknown reads as visible-but-immutable: a capability hidden rather than a
    // rejected write invited.
    for unknown in [None, Some("somethingNew")] {
        let fallback = access_role(unknown);
        assert!(fallback.may_read && !fallback.may_write);
    }
}

#[test]
fn a_calendar_that_allows_meet_makes_meet_meetings() {
    // Every captured calendar, the primary and the shared ones alike, lists `hangoutsMeet`.
    let doc: Value = serde_json::from_str(CALENDARS).unwrap();
    for entry in doc["items"].as_array().unwrap() {
        let calendar = calendar_from_json(entry).unwrap();
        assert_eq!(calendar.native_conferences, [ConferenceService::GoogleMeet]);
    }
}

#[test]
fn a_calendar_without_meet_makes_no_meeting() {
    // A Workspace admin can switch Meet off, and the classic Hangouts types are retired.
    let doc: Value = serde_json::from_str(CALENDARS).unwrap();
    let mut entry = doc["items"][0].clone();
    entry["conferenceProperties"]["allowedConferenceSolutionTypes"] =
        serde_json::json!(["eventHangout", "eventNamedHangout"]);
    assert_eq!(calendar_from_json(&entry).unwrap().native_conferences, []);
    entry
        .as_object_mut()
        .unwrap()
        .remove("conferenceProperties");
    assert_eq!(calendar_from_json(&entry).unwrap().native_conferences, []);
}

#[test]
fn a_calendar_shared_with_the_account_reads_as_what_its_role_was_seen_to_allow() {
    // Each expectation is what Google let the grantee do, probed live on the calendar these
    // entries came from: read an event's details, add one, re-share, delete the calendar, see
    // its busy time. A writer's entry also names the owner (`dataOwner`); a reader's does not.
    let doc: Value = serde_json::from_str(SHARED_ROLES).unwrap();
    let seen = [
        ("writer", [true, true, false, false, true]),
        (
            "writerWithoutPrivateAccess",
            [true, true, false, false, true],
        ),
        ("reader", [true, false, false, false, true]),
        ("freeBusyReader", [false, false, false, false, true]),
    ];
    let items = doc["items"].as_array().unwrap();
    assert_eq!(items.len(), seen.len());
    for (entry, (role, allowed)) in items.iter().zip(seen) {
        assert_eq!(entry["accessRole"], role);
        let access = calendar_from_json(entry).unwrap().access;
        let mapped = [
            access.may_read,
            access.may_write,
            access.may_share,
            access.may_delete,
            access.may_read_free_busy,
        ];
        assert_eq!(mapped, allowed, "{role}");
    }
}

#[test]
fn single_event_normalizes_zoned_time_participants_and_location() {
    let event = event(SINGLE);
    assert_eq!(event.title, "Fixture: single meeting");
    assert_eq!(event.status, EventStatus::Confirmed);
    assert_eq!(event.free_busy_status, FreeBusyStatus::Busy);
    // IANA-native: the wall clock is 10:00 in Europe/Amsterdam (no Windows-zone table).
    assert_eq!(
        event
            .start
            .zone()
            .map(engine_core::time::TimeZoneId::as_str),
        Some("Europe/Amsterdam")
    );
    assert_eq!(event.start.local().unwrap().hour(), 10);
    // A one-hour meeting.
    assert!(!event.duration.is_zero());
    assert_eq!(event.locations[0].name.as_deref(), Some("Room 1"));
    // The organizer is the owner (accepted); the guest still needs to respond.
    let organizer = event
        .participants
        .iter()
        .find(|p| p.roles.contains(&ParticipantRole::Owner))
        .unwrap();
    assert_eq!(
        organizer.participation_status,
        ParticipationStatus::Accepted
    );
    let guest = event
        .participants
        .iter()
        .find(|p| p.email.as_deref() == Some("guest@example.test"))
        .unwrap();
    assert_eq!(guest.participation_status, ParticipationStatus::NeedsAction);
    // The raw Google event rides beside the projection.
    assert!(event.extended.get("google/event").is_some());
}

#[test]
fn recurring_master_parses_the_rrule() {
    let event = event(RECURRING);
    let recurrence = event.recurrence.expect("a recurring master");
    assert_eq!(recurrence.rules.len(), 1);
    let rule = &recurrence.rules[0];
    assert_eq!(rule.frequency, Frequency::Weekly);
    assert!(matches!(rule.bound, RecurrenceBound::Count(n) if n.get() == 6));
    assert_eq!(rule.by_day.len(), 1);
    // The uid comes from iCalUID.
    assert!(event.uid.as_str().ends_with("@google.com"));
}

#[test]
fn all_day_event_is_a_zoneless_date() {
    let event = event(ALLDAY);
    assert!(event.start.is_all_day());
    assert!(event.start.zone().is_none());
    // A one-day span (start 2026-08-05, end 2026-08-06).
    assert!(!event.duration.is_zero());
}

#[test]
fn meet_event_projects_its_conference() {
    let event = event(MEET);
    assert_eq!(event.conferences.len(), 1);
    assert!(
        event.conferences[0]
            .join()
            .unwrap()
            .as_str()
            .contains("meet.google.com")
    );
}

#[test]
fn a_meeting_named_only_in_the_location_or_description_is_detected() {
    let json = serde_json::json!({
        "id": "evt-1", "iCalUID": "evt-1@example.com", "summary": "Pasted",
        "start": { "dateTime": "2026-08-03T10:00:00+02:00", "timeZone": "Europe/Amsterdam" },
        "end": { "dateTime": "2026-08-03T11:00:00+02:00", "timeZone": "Europe/Amsterdam" },
        "location": "https://video.example.com/room-12",
        "description": "<a href=\"https://teams.microsoft.com/meet/123?p=x\">Join</a>"
    });
    let event = event_from_json(&json, &calendar(), None).unwrap();
    let found: Vec<_> = event
        .conferences
        .iter()
        .map(|c| (c.join().map(ConferenceUri::as_str), c.origin))
        .collect();
    assert_eq!(
        found,
        [
            (
                Some("https://video.example.com/room-12"),
                ConferenceOrigin::Detected {
                    place: DetectedIn::Location
                }
            ),
            (
                Some("https://teams.microsoft.com/meet/123?p=x"),
                ConferenceOrigin::Detected {
                    place: DetectedIn::Description
                }
            ),
        ]
    );
}

#[test]
fn a_single_event_falls_back_to_the_event_id_when_ical_uid_is_absent() {
    let json = serde_json::json!({
        "id": "evt-1", "summary": "No UID",
        "start": { "dateTime": "2026-08-03T10:00:00+02:00", "timeZone": "Europe/Amsterdam" },
        "end": { "dateTime": "2026-08-03T11:00:00+02:00", "timeZone": "Europe/Amsterdam" }
    });
    let event = event_from_json(&json, &calendar(), None).unwrap();
    assert_eq!(event.uid.as_str(), "evt-1");
}

#[test]
fn an_endpoint_without_a_zone_falls_back_to_the_default_then_utc() {
    let json = serde_json::json!({
        "id": "evt-2", "summary": "Zoneless",
        "start": { "dateTime": "2026-08-03T10:00:00Z" },
        "end": { "dateTime": "2026-08-03T11:00:00Z" }
    });
    // With a default zone supplied, the endpoint adopts it.
    let with_default = event_from_json(&json, &calendar(), Some("Europe/Amsterdam")).unwrap();
    assert_eq!(
        with_default
            .start
            .zone()
            .map(engine_core::time::TimeZoneId::as_str),
        Some("Europe/Amsterdam")
    );
    // With none, it falls back to UTC.
    let utc = event_from_json(&json, &calendar(), None).unwrap();
    assert_eq!(
        utc.start.zone().map(engine_core::time::TimeZoneId::as_str),
        Some("UTC")
    );
}

#[test]
fn optional_and_resource_attendees_transparency_and_visibility_map() {
    let json = serde_json::json!({
        "id": "e", "summary": "Full", "status": "tentative",
        "transparency": "transparent", "visibility": "private", "description": "notes",
        "start": { "dateTime": "2026-08-03T10:00:00+02:00", "timeZone": "Europe/Amsterdam" },
        "end": { "dateTime": "2026-08-03T11:00:00+02:00", "timeZone": "Europe/Amsterdam" },
        "organizer": { "email": "org@example.test", "displayName": "Org" },
        "attendees": [
            { "email": "opt@example.test", "optional": true, "responseStatus": "tentative" },
            { "email": "room@example.test", "resource": true, "responseStatus": "accepted" },
            { "email": "dec@example.test", "responseStatus": "declined" }
        ]
    });
    let event = event_from_json(&json, &calendar(), None).unwrap();
    assert_eq!(event.status, EventStatus::Tentative);
    assert_eq!(
        event.free_busy_status,
        engine_core::calendar::FreeBusyStatus::Free
    );
    assert_eq!(event.privacy, engine_core::calendar::Privacy::Private);
    assert_eq!(event.description.as_deref(), Some("notes"));
    let opt = event
        .participants
        .iter()
        .find(|p| p.email.as_deref() == Some("opt@example.test"))
        .unwrap();
    assert!(opt.roles.contains(&ParticipantRole::Optional));
    assert_eq!(opt.participation_status, ParticipationStatus::Tentative);
    let room = event
        .participants
        .iter()
        .find(|p| p.email.as_deref() == Some("room@example.test"))
        .unwrap();
    assert_eq!(
        room.kind,
        Some(engine_core::calendar::ParticipantKind::Resource)
    );
    let dec = event
        .participants
        .iter()
        .find(|p| p.email.as_deref() == Some("dec@example.test"))
        .unwrap();
    assert_eq!(dec.participation_status, ParticipationStatus::Declined);
}

#[test]
fn a_confidential_event_is_secret_and_meet_falls_back_to_an_entry_point() {
    // No hangoutLink, but a conferenceData video entry point → still a conference.
    let json = serde_json::json!({
        "id": "e", "summary": "Conf", "visibility": "confidential",
        "start": { "dateTime": "2026-08-03T10:00:00+02:00", "timeZone": "Europe/Amsterdam" },
        "end": { "dateTime": "2026-08-03T11:00:00+02:00", "timeZone": "Europe/Amsterdam" },
        "conferenceData": { "entryPoints": [
            { "entryPointType": "phone", "uri": "tel:+100" },
            { "entryPointType": "video", "uri": "https://meet.google.com/xyz" }
        ]}
    });
    let event = event_from_json(&json, &calendar(), None).unwrap();
    assert_eq!(event.privacy, engine_core::calendar::Privacy::Secret);
    assert_eq!(event.conferences.len(), 1);
    assert_eq!(
        event.conferences[0].join().map(ConferenceUri::as_str),
        Some("https://meet.google.com/xyz")
    );
}

#[test]
fn the_organizer_who_is_also_a_guest_is_one_participant_carrying_the_answer() {
    // Google names the organizer twice — the `organizer` object *and*, when they are also
    // invited, an `attendees[]` entry (`"organizer": true, "self": true`). The projection is
    // one participant per address with a set of roles, so the two are one participant whose
    // status is the one the server holds. Answering an invitation writes exactly that
    // attendee entry, so a duplicate would let a host read the stale `accepted` of a
    // synthesized organizer instead of the answer it just sent (live-proven; see
    // `tests/fixtures/README.md`).
    let event = event(ORGANIZER_DECLINED);
    let mine: Vec<_> = event
        .participants
        .iter()
        .filter(|p| p.email.as_deref() == Some("testuser@example.test"))
        .collect();
    assert_eq!(mine.len(), 1, "one participant per address: {mine:?}");
    assert!(mine[0].roles.contains(&ParticipantRole::Owner));
    assert!(mine[0].roles.contains(&ParticipantRole::Attendee));
    assert_eq!(
        mine[0].participation_status,
        ParticipationStatus::Declined,
        "the answer the server holds wins over the organizer's implied acceptance"
    );
    // A self-organized event with no other guest has exactly that one participant.
    assert_eq!(event.participants.len(), 1);
}

#[test]
fn an_answered_invitation_reports_my_status_and_merges_the_foreign_organizer() {
    // An event *organized by someone else* (imported with a foreign organizer) that the
    // account answered `tentative`. The organizer is likewise named twice, so the same merge
    // applies to them; my own entry carries the answer.
    let event = event(INVITATION_ANSWERED);
    assert_eq!(event.participants.len(), 2, "{:?}", event.participants);
    let me = event
        .participants
        .iter()
        .find(|p| p.email.as_deref() == Some("testuser@example.test"))
        .unwrap();
    assert_eq!(me.participation_status, ParticipationStatus::Tentative);
    assert!(
        !me.roles.contains(&ParticipantRole::Owner),
        "not my meeting"
    );
    let boss = event
        .participants
        .iter()
        .find(|p| p.email.as_deref() == Some("boss@example.test"))
        .unwrap();
    assert!(boss.roles.contains(&ParticipantRole::Owner));
    assert!(boss.roles.contains(&ParticipantRole::Attendee));
    assert_eq!(boss.participation_status, ParticipationStatus::Accepted);
    assert_eq!(boss.name.as_deref(), Some("The Boss"));
}

#[test]
fn malformed_events_are_protocol_errors_not_panics() {
    assert!(event_from_json(&serde_json::json!({}), &calendar(), None).is_err());
    // A bad RRULE surfaces as a protocol error.
    assert!(
        event_from_json(
            &serde_json::json!({
                "id": "e", "summary": "x", "recurrence": ["RRULE:FREQ=NOPE"],
                "start": { "date": "2026-08-05" }, "end": { "date": "2026-08-06" }
            }),
            &calendar(),
            None
        )
        .is_err()
    );
}

#[test]
fn exdate_and_rdate_lines_become_overrides() {
    // Google's `recurrence` is raw iCalendar, so a client that syncs a calendar into it over
    // CalDAV leaves EXDATEs there. Ignoring them draws an occurrence the user had deleted.
    let mut doc: Value = serde_json::from_str(RECURRING).unwrap();
    doc["recurrence"] = serde_json::json!([
        "RRULE:FREQ=WEEKLY;COUNT=6;BYDAY=MO",
        "EXDATE;TZID=Europe/Amsterdam:20260914T093000,20260921T093000",
        "RDATE;TZID=Europe/Amsterdam:20261001T093000",
    ]);
    let event = event_from_json(&doc, &calendar(), None).unwrap();
    let recurrence = event.recurrence.expect("a recurring master");

    assert_eq!(recurrence.rules.len(), 1, "the rule still reads");
    for excluded in ["2026-09-14T09:30:00", "2026-09-21T09:30:00"] {
        assert_eq!(
            recurrence.overrides.get(&excluded.parse().unwrap()),
            Some(&RecurrenceOverride::Excluded),
            "both entries of the comma-separated EXDATE are excluded"
        );
    }
    // An RDATE adds an instance the rule does not produce, which JSCalendar states as an
    // override that patches nothing.
    let RecurrenceOverride::Patch(patch) = recurrence
        .overrides
        .get(&"2026-10-01T09:30:00".parse().unwrap())
        .expect("the RDATE is an added instance")
    else {
        panic!("an RDATE adds an instance; it does not exclude one");
    };
    assert!(patch.is_empty(), "and it changes nothing about it");
}

#[test]
fn a_malformed_exdate_entry_does_not_take_the_others_with_it() {
    // Best-effort, like the rest of the read path: one bad element must not cost the user
    // the exclusions either side of it, nor the event.
    let mut doc: Value = serde_json::from_str(RECURRING).unwrap();
    doc["recurrence"] = serde_json::json!([
        "RRULE:FREQ=WEEKLY;COUNT=6;BYDAY=MO",
        "EXDATE;TZID=Europe/Amsterdam:20260914T093000,not-a-date,20260921T093000",
    ]);
    let recurrence = event_from_json(&doc, &calendar(), None)
        .unwrap()
        .recurrence
        .expect("a recurring master");
    assert_eq!(recurrence.overrides.len(), 2);
}
