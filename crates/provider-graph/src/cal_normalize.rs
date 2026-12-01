//! Normalizing Microsoft Graph `calendar` and `event` JSON into the engine calendar
//! model.
//!
//! Graph events are neither iCalendar nor JSCalendar, so the projection maps every axis
//! faithfully and preserves the **raw Graph event** beside it in
//! [`Event::extended`](engine_core::calendar::Event::extended) (the model invariant that
//! raw is kept beside the lossy projection — `calendar-semantics.md`). Two Graph
//! realities shape it: event `start`/`end` are `{ dateTime, timeZone }` with a
//! **Windows** zone name (mapped to IANA at this boundary by the shared
//! [`resolve_zone_name`](engine_core::time::resolve_zone_name) policy — the iCalendar `TZID`
//! boundary uses it too, since Outlook-authored invitations carry the same Windows names),
//! and recurrence is a structured `patternedRecurrence` (mapped in [`crate::cal_recur`]),
//! not an `RRULE` string.
//!
//! Only `seriesMaster` and `singleInstance` events are projected. A server-expanded
//! `occurrence` is dropped upstream in [`crate::cal_fetch`] (the engine expands the master
//! itself), and an `exception` becomes an override of its series
//! ([`crate::cal_override`]) rather than an event of its own.

use std::collections::BTreeSet;

use engine_core::{
    calendar::{
        Alert, Calendar, CalendarAccess, CalendarProvenance, ConferenceService, DetectionSources,
        Event, EventStatus, FreeBusyStatus, Location, Participant, ParticipantKind,
        ParticipantRole, ParticipationStatus, Privacy, RelativeTo, Trigger, add_detected,
    },
    ids::{CalendarId, EventId, Uid},
    membership::Memberships,
    time::{
        CalendarDate, CalendarDateTime, Duration, LocalDateTime, SignedDuration, TimeZoneId,
        resolve_zone_name,
    },
    version::{ChangeKey, ETag, RevisionTokens},
};
use serde_json::Value;

use crate::{
    cal_conference,
    cal_recur::parse_recurrence,
    error::GraphError,
    json::{bool_field, datetime, opt_str, req_str, wrap_id},
};

/// The namespaced key under which the whole raw Graph event JSON is preserved.
pub(crate) const RAW_EVENT_KEY: &str = "microsoft.graph/event";

/// The event's cross-system [`Uid`] — Graph reports it under **two** names that hold
/// different values, and only one of them is the `UID` the rest of the world uses.
///
/// `uid` is the iCalendar `UID` (RFC 5545 §3.8.4.7): the organizer's own, kept verbatim
/// when the meeting was organized outside Exchange, and shared by every instance of a
/// series. `iCalUId` is Exchange's `PidLidGlobalObjectId` in hex, which **re-encodes** that
/// identity: an outside `UID` is wrapped in a `vCal-Uid` structure, and each occurrence and
/// exception is stamped with its own date, so a series does not have one of them. Measured,
/// on an invitation a CalDAV server sent an Exchange Online mailbox:
///
/// ```text
/// uid      6ca67e6b-fab4-4bbb-b2b5-6fb84dfd2ab7
/// iCalUId  040000008200E00074C5B7101A82E008…310000007643616C2D556964010000003663…
/// ```
///
/// Reading the wrapper gives a meeting one identity in the calendar and another in the iMIP
/// message that announced it, and scheduling reconciliation is keyed on exactly that value
/// (RFC 5546 §2.1.5): an answer to the mail then finds no event to write to.
///
/// `iCalUId` stays as the fallback because it is the older of the two fields and the pair
/// agree for everything Exchange organizes itself.
pub(crate) fn cross_system_uid(value: &Value) -> Option<&str> {
    opt_str(value, "uid").or_else(|| opt_str(value, "iCalUId"))
}

/// Normalizes one Graph `calendar` into a [`Calendar`] container.
///
/// # Errors
///
/// Returns [`GraphError::Protocol`] if the object lacks a usable `id`.
pub(crate) fn calendar_from_json(value: &Value) -> Result<Calendar, GraphError> {
    let id = wrap_id(CalendarId::try_from(req_str(value, "id")?), "calendar id")?;
    let mut calendar = Calendar::new(id, opt_str(value, "name").unwrap_or_default());
    // `hexColor` is a concrete `#rrggbb`; `color` is a named category ("auto", "lightBlue").
    calendar.color = opt_str(value, "hexColor")
        .filter(|c| !c.is_empty())
        .or_else(|| opt_str(value, "color").filter(|c| *c != "auto"))
        .map(str::to_owned);
    calendar.is_default = bool_field(value, "isDefaultCalendar");
    // `canEdit` is the signed-in user's right to change the calendar's events. Graph sends it on
    // every calendar; one without it keeps the owner's access, the model's default.
    if value.get("canEdit").and_then(Value::as_bool) == Some(false) {
        calendar.access = CalendarAccess::reader();
    }
    calendar.owner = value
        .get("owner")
        .and_then(|o| opt_str(o, "address"))
        .map(str::to_owned);
    calendar.provenance = provenance(value, calendar.owner.is_some());
    calendar.native_conferences = native_conferences(value);
    calendar.revisions = revisions(value);
    Ok(calendar)
}

/// Whose calendar this is, from what Graph states about it (`graph.md`, "Calendar provenance"):
///
/// - no owner and not editable: an internet calendar subscription (an `.ics` feed), measured with
///   `isSharedWithMe: true`, `isRemovable: true`;
/// - `isSharedWithMe`: another user's calendar;
/// - not editable and not shared in: one the service keeps for the account (Birthdays), which no
///   account measured had;
/// - otherwise the account's own.
fn provenance(value: &Value, has_owner: bool) -> CalendarProvenance {
    let editable = value.get("canEdit").and_then(Value::as_bool) != Some(false);
    if !has_owner && !editable {
        CalendarProvenance::Subscribed
    } else if bool_field(value, "isSharedWithMe") {
        CalendarProvenance::Shared
    } else if !editable {
        CalendarProvenance::Generated
    } else {
        CalendarProvenance::Own
    }
}

/// The meetings the calendar's server makes itself, from `allowedOnlineMeetingProviders`.
///
/// Only `teamsForBusiness` makes one: `skypeForBusiness` and `skypeForConsumer` name retired
/// services, and `unknown` (what a personal account lists) names none.
fn native_conferences(value: &Value) -> Vec<ConferenceService> {
    let lists_teams = value
        .get("allowedOnlineMeetingProviders")
        .and_then(Value::as_array)
        .is_some_and(|providers| providers.iter().any(|p| p == "teamsForBusiness"));
    if lists_teams {
        vec![ConferenceService::Teams]
    } else {
        Vec::new()
    }
}

/// Normalizes one Graph `event` (`seriesMaster` or `singleInstance`) into an [`Event`]
/// belonging to `calendar` (the bound collection — Graph event JSON does not name its
/// own calendar).
///
/// # Errors
///
/// Returns [`GraphError::Protocol`] on a missing `id`/`uid`, an unparseable
/// time/duration/recurrence, or a malformed field.
pub(crate) fn event_from_json(value: &Value, calendar: &CalendarId) -> Result<Event, GraphError> {
    let id = wrap_id(EventId::try_from(req_str(value, "id")?), "event id")?;
    let uid_raw = cross_system_uid(value)
        .ok_or_else(|| GraphError::protocol("event has neither uid nor iCalUId"))?;
    let uid = Uid::new(uid_raw).map_err(|e| GraphError::protocol(format!("bad event uid: {e}")))?;

    let all_day = bool_field(value, "isAllDay");
    let start = parse_endpoint(value, "start", all_day)?;
    let end = parse_endpoint(value, "end", all_day)?;
    let duration = start
        .duration_until(&end)
        .map_err(|e| GraphError::protocol(format!("bad event start/end: {e}")))?;

    let mut event = Event::new(id, uid, Memberships::of_one(calendar.clone()), start);
    event.duration = duration;
    opt_str(value, "subject")
        .unwrap_or_default()
        .clone_into(&mut event.title);
    event.description = description(value);
    event.status = if bool_field(value, "isCancelled") {
        EventStatus::Cancelled
    } else {
        EventStatus::Confirmed
    };
    event.free_busy_status = free_busy_status(value);
    event.privacy = privacy(value);
    event.priority = priority(value);
    event.alerts = alerts(value);
    event.created = datetime(value, "createdDateTime")?;
    event.updated = datetime(value, "lastModifiedDateTime")?;
    event.recurrence = parse_recurrence(value)?;
    event.participants = participants(value);
    event.locations = locations(value);
    event.conferences = cal_conference::conferences(value);
    // The whole body, not the preview the description falls back to: an HTML body holds
    // its links in `href`s the preview leaves out.
    add_detected(
        &mut event.conferences,
        &DetectionSources {
            locations: &event.locations,
            description: value
                .get("body")
                .and_then(|body| opt_str(body, "content"))
                .or(event.description.as_deref()),
            ..DetectionSources::default()
        },
    );
    event.categories = categories(value);
    event.revisions = revisions(value);
    // Preserve the provider-native payload beside the projection (Graph is neither
    // iCal nor JSCalendar, so it rides `extended`, not `raw_ical`/`raw_jscalendar`).
    event.extended.set(RAW_EVENT_KEY, value.clone());
    Ok(event)
}

/// `showAs`: only `free` leaves the time free. JSCalendar and iCalendar know free and busy
/// alone, so `tentative`, `oof` and `workingElsewhere` read as busy.
pub(crate) fn free_busy_status(value: &Value) -> FreeBusyStatus {
    match opt_str(value, "showAs") {
        Some("free") => FreeBusyStatus::Free,
        _ => FreeBusyStatus::Busy,
    }
}

/// `sensitivity`: Outlook's `personal` has no peer and reads as public, as `normal` does.
pub(crate) fn privacy(value: &Value) -> Privacy {
    match opt_str(value, "sensitivity") {
        Some("private") => Privacy::Private,
        Some("confidential") => Privacy::Secret,
        _ => Privacy::Public,
    }
}

/// `importance` as an RFC 5545 priority: `high` the highest (1), `low` the lowest (9), and
/// `normal`, which every event has unless somebody set another, none (0).
pub(crate) fn priority(value: &Value) -> u8 {
    match opt_str(value, "importance") {
        Some("high") => 1,
        Some("low") => 9,
        _ => 0,
    }
}

/// The reminder: `reminderMinutesBeforeStart` before the start while `isReminderOn`. Outlook
/// holds one reminder per event, and fires it on screen. A negative number is a reminder after
/// the start, and a fractional one counts seconds.
pub(crate) fn alerts(value: &Value) -> Vec<Alert> {
    let minutes = value
        .get("reminderMinutesBeforeStart")
        .and_then(Value::as_f64)
        .filter(|minutes| minutes.is_finite() && minutes.abs() < 1e9);
    let (true, Some(minutes)) = (bool_field(value, "isReminderOn"), minutes) else {
        return Vec::new();
    };
    // Whole seconds: a minute count with a fraction (a protocol the wire does not promise) is
    // read to the nearest second, which `abs() < 1e9` keeps inside `u64`.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let seconds = (minutes.abs() * 60.0).round() as u64;
    let Ok(span) = Duration::from_parts(0, 0, 0, 0, seconds, 0) else {
        return Vec::new();
    };
    let offset = if minutes < 0.0 {
        SignedDuration::after(span)
    } else {
        SignedDuration::before(span)
    };
    vec![Alert::display(Trigger::Offset {
        offset,
        relative_to: RelativeTo::Start,
    })]
}

/// The `categories`, by name.
pub(crate) fn categories(value: &Value) -> BTreeSet<String> {
    value
        .get("categories")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

/// Parses a Graph `{ dateTime, timeZone }` endpoint into a [`CalendarDateTime`]: an
/// all-day event is a zoneless [`Date`](CalendarDateTime::Date); a timed event is
/// [`Zoned`](CalendarDateTime::Zoned) with the Windows zone mapped to IANA.
pub(crate) fn parse_endpoint(
    value: &Value,
    key: &str,
    all_day: bool,
) -> Result<CalendarDateTime, GraphError> {
    let obj = value
        .get(key)
        .ok_or_else(|| GraphError::protocol(format!("event has no {key}")))?;
    let raw = req_str(obj, "dateTime")?;
    let local: LocalDateTime = raw
        .parse()
        .map_err(|e| GraphError::protocol(format!("bad {key} dateTime {raw:?}: {e}")))?;
    if all_day {
        let date = CalendarDate::new(local.year(), local.month(), local.day())
            .map_err(|e| GraphError::protocol(format!("bad all-day {key}: {e}")))?;
        return Ok(CalendarDateTime::Date(date));
    }
    let zone = resolve_zone(opt_str(obj, "timeZone").unwrap_or("UTC"))?;
    Ok(CalendarDateTime::Zoned { local, zone })
}

/// Resolves a Graph zone name to a [`TimeZoneId`]. Graph echoes whatever name the request's
/// `Prefer: outlook.timezone` asked for and returns a **Windows** name without one, so both
/// are accepted — and a series master is deliberately asked for in its own authoring zone,
/// which Outlook writes as a Windows name ([`crate::cal_fetch`]). A known Windows name maps
/// through the CLDR table, an IANA name (`Region/City`) is used as-is, and anything else
/// (a legacy `tzone://Microsoft/Custom`, or an unknown name) is preserved as a custom
/// zone rather than guessed (`calendar-semantics.md`).
fn resolve_zone(name: &str) -> Result<TimeZoneId, GraphError> {
    resolve_zone_name(name).map_err(|e| GraphError::protocol(format!("bad zone {name:?}: {e}")))
}

/// The event description: the `body` when Graph sent it as text, which the sync asks for
/// ([`crate::cal_fetch`]), else the server-computed `bodyPreview`, cut at 255 characters.
fn description(value: &Value) -> Option<String> {
    let body = value.get("body");
    let text = if body.and_then(|b| opt_str(b, "contentType")) == Some("text") {
        body.and_then(|b| opt_str(b, "content"))
    } else {
        None
    };
    text.or_else(|| opt_str(value, "bodyPreview"))
        .filter(|c| !c.is_empty())
        .map(str::to_owned)
}

/// The organizer (role owner) plus every attendee — **one participant per address**.
///
/// Which copy of the meeting this is decides whether there is anything to merge, and only a
/// live invitation shows it: in the **organizer's own** copy Graph omits them from
/// `attendees`, while in an **invitee's** copy it lists them *both* as `organizer` and as an
/// `attendees[]` entry. The projection is JSCalendar-shaped — one participant per address
/// with a *set* of roles (`engine-ical`'s `party` module states the rule for iCalendar) — so
/// the pair becomes one participant carrying the `owner` role.
///
/// **The organizer's status is not taken from that entry.** Graph writes `"none"` there,
/// because it never records a response *from* an organizer, so adopting it would report the
/// person who called the meeting as not having answered. `"none"` on a real guest does mean
/// "has not responded" and is kept ([`attendee_from_json`]) — the carve-out is only for the
/// address that is already the owner. (Google is the opposite: it tracks the organizer's own
/// `responseStatus` and moves it on an RSVP, so there the entry is authoritative —
/// `calendar-semantics.md`.)
pub(crate) fn participants(value: &Value) -> Vec<Participant> {
    let mut out: Vec<Participant> = Vec::new();
    if let Some(email) = value
        .get("organizer")
        .and_then(|o| o.get("emailAddress"))
        .and_then(address)
    {
        let mut organizer = Participant::attendee(&email.0);
        organizer.name = email.1;
        organizer.roles = [ParticipantRole::Owner].into_iter().collect();
        organizer.participation_status = ParticipationStatus::Accepted;
        organizer.expect_reply = false;
        out.push(organizer);
    }
    for attendee in value
        .get("attendees")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(email) = attendee.get("emailAddress").and_then(address) {
            let entry = attendee_from_json(attendee, email.clone());
            match out.iter_mut().find(|p| {
                p.email
                    .as_deref()
                    .is_some_and(|known| known.eq_ignore_ascii_case(&email.0))
            }) {
                // The only address that can already be present is the organizer's, and their
                // entry never carries an answer — so the roles union and the owner's status
                // stands. Nothing here reads the entry's `status`.
                Some(existing) => {
                    existing.roles.extend(entry.roles);
                    existing.kind = entry.kind.or_else(|| existing.kind.take());
                    existing.name = entry.name.or_else(|| existing.name.take());
                }
                None => out.push(entry),
            }
        }
    }
    out
}

/// One Graph attendee → a [`Participant`], mapping the `type` to a role and the
/// `status.response` to a participation status.
fn attendee_from_json(attendee: &Value, email: (String, Option<String>)) -> Participant {
    let mut participant = Participant::attendee(&email.0);
    participant.name = email.1;
    participant.roles = match opt_str(attendee, "type") {
        Some("optional") => [ParticipantRole::Optional].into_iter().collect(),
        _ => [ParticipantRole::Attendee].into_iter().collect(),
    };
    if opt_str(attendee, "type") == Some("resource") {
        participant.kind = Some(ParticipantKind::Resource);
    }
    participant.participation_status =
        match attendee.get("status").and_then(|s| opt_str(s, "response")) {
            Some("accepted" | "organizer") => ParticipationStatus::Accepted,
            Some("declined") => ParticipationStatus::Declined,
            Some("tentativelyAccepted") => ParticipationStatus::Tentative,
            _ => ParticipationStatus::NeedsAction,
        };
    participant
}

/// A Graph `emailAddress` object → `(address, name?)`, or `None` without an address.
fn address(email: &Value) -> Option<(String, Option<String>)> {
    let addr = opt_str(email, "address").filter(|a| !a.is_empty())?;
    Some((addr.to_owned(), opt_str(email, "name").map(str::to_owned)))
}

/// The physical `locations` (falling back to the singular `location`), without the one
/// Exchange adds to an online meeting ([`cal_conference::is_placeholder`]).
fn locations(value: &Value) -> Vec<Location> {
    let array = value.get("locations").and_then(Value::as_array);
    let items: Vec<&Value> = match array {
        Some(list) if !list.is_empty() => list.iter().collect(),
        _ => value.get("location").into_iter().collect(),
    };
    items
        .into_iter()
        .filter(|loc| !cal_conference::is_placeholder(value, loc))
        .filter_map(|loc| {
            let name = opt_str(loc, "displayName").filter(|n| !n.is_empty())?;
            let mut location = Location::named(name);
            location.coordinates = coordinates(loc);
            Some(location)
        })
        .collect()
}

/// A `geo:` URI from a location's `latitude`/`longitude`, if both are present.
fn coordinates(loc: &Value) -> Option<String> {
    let coords = loc.get("coordinates")?;
    let lat = coords.get("latitude").and_then(Value::as_f64)?;
    let lon = coords.get("longitude").and_then(Value::as_f64)?;
    Some(format!("geo:{lat},{lon}"))
}

/// The revision tokens Graph supplies: the `@odata.etag` and the `changeKey`.
fn revisions(value: &Value) -> RevisionTokens {
    RevisionTokens {
        etag: opt_str(value, "@odata.etag").map(ETag::new),
        change_key: opt_str(value, "changeKey").map(ChangeKey::new),
        ..RevisionTokens::none()
    }
}

#[cfg(test)]
#[path = "cal_normalize_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "cal_provenance_tests.rs"]
mod provenance_tests;
