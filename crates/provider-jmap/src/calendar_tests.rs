use engine_core::calendar::{
    CalendarAccess, ConferenceOrigin, ConferenceUri, DetectedIn, RecurrenceSkip,
};
use serde_json::json;

use super::*;

const CALENDAR_GET: &str = include_str!("../tests/fixtures/calendar_get.json");
const EVENT_GET: &str = include_str!("../tests/fixtures/calendarevent_get.json");
const EVENT_GET_RULE_PARTS: &str =
    include_str!("../tests/fixtures/calendarevent_get_rule_parts.json");

fn events() -> Vec<Event> {
    let doc: Value = serde_json::from_str(EVENT_GET).unwrap();
    doc["list"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| event_from_json(e).unwrap())
        .collect()
}

fn by_uid(uid: &str) -> Event {
    events()
        .into_iter()
        .find(|e| e.uid.as_str() == uid)
        .unwrap_or_else(|| panic!("no event with uid {uid}"))
}

#[test]
fn calendar_container_normalizes() {
    let doc: Value = serde_json::from_str(CALENDAR_GET).unwrap();
    let calendar = calendar_from_json(&doc["list"][0]).unwrap();
    assert!(calendar.is_default);
    assert!(calendar.name.contains("Stalwart Calendar"));
}

/// A calendar shared read-only (captured: dave's, as alice) carries the rights it was shared
/// with; the user's own calendar keeps every right.
#[test]
fn a_calendar_carries_the_callers_rights() {
    let own: Value = serde_json::from_str(CALENDAR_GET).unwrap();
    assert_eq!(
        calendar_from_json(&own["list"][0]).unwrap().access,
        CalendarAccess::owner()
    );
    let shared: Value = serde_json::from_str(include_str!(
        "../tests/fixtures/calendar_get_shared_read_only.json"
    ))
    .unwrap();
    let calendar = calendar_from_json(&shared["methodResponses"][0][1]["list"][0]).unwrap();
    assert_eq!(
        calendar.access,
        CalendarAccess {
            may_read: true,
            may_write: false,
            may_share: false,
            may_delete: false,
            may_rsvp: false,
            may_read_free_busy: true,
        }
    );
}

#[test]
fn a_right_missing_from_the_object_is_withheld_and_no_object_is_the_owners() {
    let partial = json!({ "id": "c", "myRights": { "mayReadItems": true, "mayWriteAll": true } });
    let access = calendar_from_json(&partial).unwrap().access;
    assert!(access.may_read && access.may_write);
    assert!(!access.may_rsvp && !access.may_share && !access.may_delete);
    assert!(!access.may_read_free_busy);
    // `mayWriteOwn` alone is not `may_write`: it covers the user's own events, and a host
    // offering to edit someone else's would be refused.
    let own_only = json!({ "id": "c", "myRights": { "mayReadItems": true, "mayWriteOwn": true } });
    assert!(!calendar_from_json(&own_only).unwrap().access.may_write);
    assert_eq!(
        calendar_from_json(&json!({ "id": "c" })).unwrap().access,
        CalendarAccess::owner()
    );
}

#[test]
fn all_seed_events_normalize_and_preserve_raw() {
    let all = events();
    assert_eq!(all.len(), 6);
    for event in &all {
        assert!(event.raw_jscalendar.is_some(), "raw JSCalendar preserved");
    }
}

#[test]
fn zoned_event_carries_its_zone_and_location() {
    let one_off = by_uid("oneoff-2001@test.local");
    assert_eq!(
        one_off.start.zone().map(TimeZoneId::as_str),
        Some("Europe/Amsterdam")
    );
    assert_eq!(one_off.duration, "PT1H".parse().unwrap());
    assert_eq!(one_off.locations[0].name.as_deref(), Some("Amsterdam HQ"));
}

#[test]
fn recurring_event_maps_rule_and_overrides() {
    let weekly = by_uid("weekly-2002@test.local");
    assert!(weekly.is_recurring());
    let recurrence = weekly.recurrence.as_ref().unwrap();
    let rule = &recurrence.rules[0];
    assert_eq!(rule.frequency, Frequency::Weekly);
    assert_eq!(
        rule.bound,
        RecurrenceBound::Count(NonZeroU32::new(8).unwrap())
    );
    assert_eq!(rule.by_day[0].day, Weekday::Mo);
    // The excluded instance and the moved instance both became overrides.
    let excluded: LocalDateTime = "2026-01-19T09:30:00".parse().unwrap();
    assert!(recurrence.is_excluded(&excluded));
    let moved: LocalDateTime = "2026-01-26T09:30:00".parse().unwrap();
    assert!(matches!(
        recurrence.overrides.get(&moved),
        Some(RecurrenceOverride::Patch(_))
    ));
}

#[test]
fn meeting_maps_participants() {
    let meeting = by_uid("meeting-2003@test.local");
    assert_ne!(meeting.participants, []);
    let alice = meeting
        .participants
        .iter()
        .find(|p| p.email.as_deref() == Some("alice@test.local"))
        .expect("alice is a participant");
    assert_eq!(alice.participation_status, ParticipationStatus::Accepted);
    assert!(alice.has_role(&ParticipantRole::Chair));
}

#[test]
fn duplicate_calendar_addresses_merge_into_one_participant() {
    let event = event_from_json(&json!({
        "@type": "Event",
        "id": "duplicate-owner",
        "calendarIds": { "b": true },
        "uid": "duplicate-owner@test.local",
        "title": "Meeting",
        "start": "2026-08-01T09:00:00",
        "duration": "PT30M",
        "participants": {
            "server": {
                "@type": "Participant",
                "calendarAddress": "mailto:owner@example.com",
                "name": "Owner",
            },
            "client": {
                "@type": "Participant",
                "calendarAddress": "MAILTO:Owner@Example.com",
                "roles": { "owner": true, "chair": true },
                "participationStatus": "accepted",
            },
            "guest": {
                "@type": "Participant",
                "calendarAddress": "mailto:guest@example.com",
                "roles": { "required": true },
                "participationStatus": "needs-action",
            },
        },
    }))
    .unwrap();

    assert_eq!(event.participants.len(), 2);
    let owner = event
        .participants
        .iter()
        .find(|participant| participant.email.as_deref() == Some("owner@example.com"))
        .unwrap();
    assert_eq!(owner.name.as_deref(), Some("Owner"));
    assert_eq!(owner.participation_status, ParticipationStatus::Accepted);
    assert!(owner.has_role(&ParticipantRole::Owner));
    assert!(owner.has_role(&ParticipantRole::Chair));
    let guest = event
        .participants
        .iter()
        .find(|participant| participant.email.as_deref() == Some("guest@example.com"))
        .unwrap();
    assert!(guest.has_role(&ParticipantRole::Attendee));
}

#[test]
fn a_jscalendar_1_0_participant_still_has_an_address() {
    // The fixture above is JSCalendar **2.0** (`calendarAddress`), which is what Stalwart
    // serves. RFC 8984 — 1.0 — states the same fact as `sendTo`, a map of *method* → URI,
    // and 2.0 reserves that name, so no server sets both. Reading only 2.0 would leave every
    // participant on a 1.0 server with `email: None`: they would render nameless, reconcile
    // against nothing, and no invitation on that server could be answered.
    let one_zero = json!({
        "@type": "Event",
        "id": "z1",
        "calendarIds": { "b": true },
        "uid": "onezero@test.local",
        "title": "Older server",
        "start": "2026-08-01T09:00:00",
        "duration": "PT30M",
        "participants": {
            "p1": {
                "@type": "Participant",
                "name": "Bob Tester",
                "sendTo": { "imip": "mailto:bob@test.local" },
                "participationStatus": "accepted",
            },
            // Non-mail methods are not addresses. Letting one through would put a `tel:` or
            // an `https:` URI in a field the whole engine treats as an email address.
            "p2": { "@type": "Participant", "sendTo": { "other": "https://example.com/rsvp" } },
        },
    });
    let event = event_from_json(&one_zero).unwrap();
    let bob = event
        .participants
        .iter()
        .find(|p| p.name.as_deref() == Some("Bob Tester"))
        .expect("the 1.0 participant is projected");
    assert_eq!(bob.email.as_deref(), Some("bob@test.local"));
    assert!(
        event.participants.iter().any(|p| p.email.is_none()),
        "a participant reachable only by a non-mail method has no email address, and saying \
         so is better than inventing one"
    );
}

#[test]
fn a_meeting_link_in_a_location_or_the_description_is_detected() {
    let event = event_from_json(&json!({
        "id": "e1", "uid": "e1@test.local", "calendarIds": { "c1": true },
        "start": "2026-06-01T09:00:00", "timeZone": "Europe/Amsterdam", "duration": "PT1H",
        "locations": { "l": { "@type": "Location", "name": "Zoom: https://zoom.us/j/987" } },
        "description": "Or by phone. https://zoom.us/j/987?pwd=x and https://meet.google.com/abc-defg-hij"
    }))
    .unwrap();
    let found: Vec<_> = event
        .conferences
        .iter()
        .map(|c| (c.join().map(ConferenceUri::as_str), c.origin))
        .collect();
    assert_eq!(
        found,
        [
            (
                Some("https://zoom.us/j/987?pwd=x"),
                ConferenceOrigin::Detected {
                    place: DetectedIn::Location
                }
            ),
            (
                Some("https://meet.google.com/abc-defg-hij"),
                ConferenceOrigin::Detected {
                    place: DetectedIn::Description
                }
            ),
        ]
    );
}

#[test]
fn virtual_location_maps_to_a_conference() {
    let virt = by_uid("virtual-2004@test.local");
    assert_eq!(
        virt.conferences[0].join().map(ConferenceUri::as_str),
        Some("https://meet.example.com/harness-room")
    );
}

#[test]
fn all_day_event_is_a_zone_invariant_date() {
    let all_day = by_uid("allday-2005@test.local");
    assert!(all_day.is_all_day());
    assert!(all_day.start.zone().is_none());
}

#[test]
fn floating_event_has_no_zone_but_a_wall_clock() {
    let floating = by_uid("floating-2006@test.local");
    assert!(floating.start.is_floating());
    assert!(floating.start.local().is_some());
}

fn base_event(extra: serde_json::Value) -> serde_json::Value {
    let mut obj = serde_json::json!({
        "id": "e", "uid": "u@h", "calendarIds": { "c": true },
        "start": "2026-01-01T09:00:00", "timeZone": "Etc/UTC"
    });
    let map = obj.as_object_mut().unwrap();
    if let serde_json::Value::Object(fields) = extra {
        for (key, value) in fields {
            map.insert(key, value);
        }
    }
    obj
}

#[test]
fn recurrence_rule_maps_interval_until_and_by_parts() {
    let event = event_from_json(&base_event(serde_json::json!({
        "recurrenceRule": {
            "frequency": "monthly", "interval": 2, "byMonthDay": [1, -1],
            "byMonth": ["3", "6"], "firstDayOfWeek": "su",
            "until": "2026-12-31T09:00:00"
        }
    })))
    .unwrap();
    let rule = &event.recurrence.unwrap().rules[0];
    assert_eq!(rule.frequency, Frequency::Monthly);
    assert_eq!(rule.interval.get(), 2);
    assert_eq!(rule.by_month_day, vec![1, -1]);
    assert_eq!(rule.by_month, vec!["3".to_owned(), "6".to_owned()]);
    assert_eq!(rule.first_day_of_week, Weekday::Su);
    assert!(matches!(rule.bound, RecurrenceBound::Until(_)));
}

#[test]
fn nth_weekday_locations_and_keywords() {
    let event = event_from_json(&base_event(serde_json::json!({
        "recurrenceRule": { "frequency": "monthly", "byDay": [{ "day": "fr", "nthOfPeriod": -1 }] },
        "locations": { "l": { "@type": "Location" } },
        "virtualLocations": { "v": { "@type": "VirtualLocation" } },
        "keywords": { "kw": true }, "categories": { "cat": true },
        "status": "cancelled", "freeBusyStatus": "free", "privacy": "private", "color": "#abc"
    })))
    .unwrap();
    let rule = &event.recurrence.as_ref().unwrap().rules[0];
    assert_eq!(rule.by_day[0].nth_of_period.unwrap().get(), -1);
    // A nameless location still normalizes; a virtual location without a uri is dropped.
    assert_eq!(event.locations.len(), 1);
    assert_eq!(event.conferences, []);
    assert!(event.keywords.contains("kw") && event.categories.contains("cat"));
    assert!(event.is_cancelled());
    assert_eq!(event.color.as_deref(), Some("#abc"));
}

#[test]
fn plural_recurrence_rules_array_and_sequence() {
    let event = event_from_json(&base_event(serde_json::json!({
        "sequence": 3,
        "recurrenceRules": [{ "frequency": "daily", "interval": 3 }]
    })))
    .unwrap();
    assert_eq!(event.sequence, 3);
    let rule = &event.recurrence.unwrap().rules[0];
    assert_eq!(rule.frequency, Frequency::Daily);
    assert_eq!(rule.interval.get(), 3);
}

#[test]
fn bad_recurrence_parts_error_without_panicking() {
    // Missing frequency.
    assert!(event_from_json(&base_event(serde_json::json!({ "recurrenceRule": {} }))).is_err());
    // Unknown weekday in byDay.
    assert!(
        event_from_json(&base_event(serde_json::json!({
            "recurrenceRule": { "frequency": "weekly", "byDay": [{ "day": "xx" }] }
        })))
        .is_err()
    );
    // Unparseable recurrence-id key.
    assert!(
        event_from_json(&base_event(serde_json::json!({
            "recurrenceOverrides": { "not-a-date": { "title": "x" } }
        })))
        .is_err()
    );
}

#[test]
fn floating_calendar_and_bad_calendar_timezone() {
    // A calendar with a bad timeZone errors rather than panicking.
    assert!(calendar_from_json(&serde_json::json!({ "id": "c", "timeZone": 5 })).is_ok());
    let cal = calendar_from_json(&serde_json::json!({
        "id": "c", "name": "Work", "color": "red", "sortOrder": 3,
        "isSubscribed": true, "isDefault": false, "timeZone": "Europe/Berlin"
    }))
    .unwrap();
    assert_eq!(cal.time_zone.as_ref().unwrap().as_str(), "Europe/Berlin");
    assert!(cal.is_subscribed && !cal.is_default);
}

#[test]
fn a_calendar_is_visible_as_the_server_says_and_unknown_where_it_does_not() {
    // JMAP Calendars: `isVisible` is not `isSubscribed`; absent is unreported.
    let visible = |extra: serde_json::Value| {
        let mut object = serde_json::json!({ "id": "c", "isSubscribed": true });
        object
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        calendar_from_json(&object).unwrap().is_visible
    };
    assert_eq!(visible(serde_json::json!({})), None);
    assert_eq!(
        visible(serde_json::json!({ "isVisible": true })),
        Some(true)
    );
    assert_eq!(
        visible(serde_json::json!({ "isVisible": false })),
        Some(false)
    );
    let hidden_but_subscribed = calendar_from_json(
        &serde_json::json!({ "id": "c", "isSubscribed": true, "isVisible": false }),
    )
    .unwrap();
    assert!(hidden_but_subscribed.is_subscribed && hidden_but_subscribed.is_visible == Some(false));
}

#[test]
fn malformed_event_errors_without_panicking() {
    assert!(
        event_from_json(&serde_json::json!({ "uid": "x", "start": "2026-01-01T00:00:00" }))
            .is_err()
    );
    assert!(
            event_from_json(&serde_json::json!({ "id": "e", "uid": "x", "calendarIds": {}, "start": "2026-01-01T00:00:00" }))
                .is_err()
        );
}

#[test]
fn every_by_part_jscalendar_carries_reaches_the_rule() {
    // A part dropped here does not read as missing downstream — it reads as a *different
    // rule*. The expander refuses BYSETPOS/BYWEEKNO/BYYEARDAY/BYHOUR-and-finer and reports
    // the event as unexpandable (`calendar-semantics.md`); a rule that arrives without them
    // sails past that check and is expanded as if the part had never been asked for, so the
    // series silently generates the wrong dates instead of declining to generate any.
    let event = event_from_json(&base_event(serde_json::json!({
        "recurrenceRule": {
            "frequency": "monthly", "byDay": [{ "day": "we" }], "bySetPosition": [4],
            "byWeekNo": [3, -1], "byYearDay": [100, -5],
            "byHour": [9, 17], "byMinute": [0, 30], "bySecond": [15]
        }
    })))
    .unwrap();
    let rule = &event.recurrence.unwrap().rules[0];
    assert_eq!(rule.by_set_position, vec![4]);
    assert_eq!(rule.by_week_no, vec![3, -1]);
    assert_eq!(rule.by_year_day, vec![100, -5]);
    assert_eq!(rule.by_hour, vec![9, 17]);
    assert_eq!(rule.by_minute, vec![0, 30]);
    assert_eq!(rule.by_second, vec![15]);
}

#[test]
fn a_non_gregorian_rule_keeps_its_rscale_and_skip() {
    // Dropping `rscale` is the worst case of the same defect: a Hebrew-calendar rule that
    // arrives as Gregorian is not refused, it is expanded onto the wrong dates entirely.
    let event = event_from_json(&base_event(serde_json::json!({
        "recurrenceRule": { "frequency": "yearly", "rscale": "hebrew", "skip": "forward" }
    })))
    .unwrap();
    let rule = &event.recurrence.unwrap().rules[0];
    assert_eq!(rule.rscale.as_deref(), Some("hebrew"));
    assert_eq!(rule.skip, RecurrenceSkip::Forward);
}

#[test]
fn rendering_a_rule_and_reading_it_back_returns_the_same_rule() {
    // The guard the dropped parts got past. `calendar_rule.rs` renders every part this
    // adapter can express and `parse_rule` reads them back, so the two halves cannot drift
    // apart again without this failing — which is how six of them drifted in the first
    // place, each half correct on its own and only the pair wrong.
    let mut rule = RecurrenceRule::new(Frequency::Monthly);
    rule.interval = NonZeroU32::new(3).unwrap();
    rule.first_day_of_week = Weekday::Su;
    rule.by_day = vec![NDay {
        day: Weekday::We,
        nth_of_period: NonZeroI32::new(-1),
    }];
    rule.by_month_day = vec![1, -1];
    rule.by_month = vec!["3".to_owned(), "6L".to_owned()];
    rule.by_year_day = vec![100, -5];
    rule.by_week_no = vec![3, -1];
    rule.by_hour = vec![9, 17];
    rule.by_minute = vec![0, 30];
    rule.by_second = vec![15];
    rule.by_set_position = vec![4];
    rule.bound = RecurrenceBound::Count(NonZeroU32::new(12).unwrap());

    let rendered = crate::calendar_rule::render_rule(&rule).unwrap();
    assert_eq!(parse_rule(&rendered).unwrap(), rule);
}

#[test]
fn a_captured_by_set_position_series_parses_as_the_server_sent_it() {
    // Real `CalendarEvent/get` bytes from the Stalwart harness, for an event PUT over CalDAV
    // and read back over JMAP — the path the dropped parts were found on. The hand-written
    // tests above prove the parser reads the keys it is given; this proves those are the keys
    // a real server actually sends, which no fake executor can establish (`AGENTS.md`).
    let args: Value = serde_json::from_str(EVENT_GET_RULE_PARTS).unwrap();
    let event = event_from_json(&args["list"][0]).unwrap();
    assert_eq!(event.uid.as_str(), "setpos-2007@test.local");
    let rule = &event.recurrence.as_ref().unwrap().rules[0];
    assert_eq!(rule.frequency, Frequency::Monthly);
    assert_eq!(rule.by_day[0].day, Weekday::We);
    assert_eq!(
        rule.by_set_position,
        vec![4],
        "the fourth Wednesday; without this the same rule reads as every Wednesday"
    );
}
