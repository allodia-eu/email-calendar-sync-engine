//! Normalizing Google Calendar `calendarList` entries and `event` JSON into the engine
//! calendar model.
//!
//! Google events are neither iCalendar nor JSCalendar, so the projection maps every axis
//! faithfully and preserves the **raw Google event** beside it in
//! [`Event::extended`](engine_core::calendar::Event::extended) (the model invariant that
//! raw is kept beside the lossy projection — `calendar-semantics.md`). Two facts make
//! this *simpler* than Graph:
//!
//! - Event `start`/`end` are `{ dateTime, timeZone }` with an **IANA** zone (e.g.
//!   `Europe/Amsterdam`) — no Windows-zone table. The `dateTime` is RFC 3339 with the zone's
//!   offset; the wall clock (before the offset) paired with the IANA `timeZone` is the zoned value.
//!   An all-day event is `{ date }` (zoneless).
//! - Recurrence is an array of **RFC 5545 `RRULE` strings**, parsed through the shared
//!   [`engine_core::calendar::parse_rrule`] (the same parser CalDAV uses).
//!
//! Only masters (`recurrence` present) and single events are projected; a per-instance
//! override (`recurringEventId` + `originalStartTime`) is **available** but deferred
//! (cross-object master/override dedup is still staged — `calendar-semantics.md`), so the
//! fetch layer keeps masters/singles and drops `cancelled` instances as tombstones.

use engine_core::{
    calendar::{
        Calendar, CalendarAccess, CalendarProvenance, ConferenceService, DetectionSources, Event,
        EventStatus, FreeBusyStatus, Location, Participant, ParticipantKind, ParticipantRole,
        ParticipationStatus, Privacy, Recurrence, RecurrenceOverride, add_detected,
    },
    ids::{CalendarId, Uid},
    membership::Memberships,
    patch::PatchObject,
    time::{CalendarDate, CalendarDateTime, LocalDateTime, TimeZoneId},
    version::{ETag, RevisionTokens},
};
use engine_ical::{parse_recurrence_dates, parse_series_rrule};
use serde_json::Value;

use crate::{
    cal_conference,
    cal_override::local_of,
    error::GoogleError,
    json::{bool_field, datetime, opt_str, req_str, wrap_id},
};

/// The namespaced key under which the whole raw Google event JSON is preserved.
pub(crate) const RAW_EVENT_KEY: &str = "google/event";

/// Normalizes one Google `calendarList` entry into a [`Calendar`] container.
///
/// # Errors
///
/// Returns [`GoogleError::Protocol`] if the entry lacks a usable `id`.
pub(crate) fn calendar_from_json(value: &Value) -> Result<Calendar, GoogleError> {
    let id = wrap_id(CalendarId::try_from(req_str(value, "id")?), "calendar id")?;
    let mut calendar = Calendar::new(id, opt_str(value, "summary").unwrap_or_default());
    calendar.description = opt_str(value, "description")
        .filter(|d| !d.is_empty())
        .map(str::to_owned);
    // `backgroundColor` is a concrete `#rrggbb`; `colorId` is an index into a palette.
    calendar.color = opt_str(value, "backgroundColor")
        .filter(|c| !c.is_empty())
        .map(str::to_owned);
    calendar.is_default = bool_field(value, "primary");
    // `selected` is "whether the calendar content shows up in the calendar UI" (default false:
    // an unselected entry omits it); `hidden` is sent, as true, only for a calendar hidden from
    // the list.
    calendar.is_visible = Some(bool_field(value, "selected") && !bool_field(value, "hidden"));
    // The primary calendar's id is the account's own address.
    if calendar.is_default {
        calendar.owner = opt_str(value, "id").map(str::to_owned);
    }
    calendar.time_zone = match opt_str(value, "timeZone") {
        Some(zone) => Some(
            TimeZoneId::iana(zone)
                .map_err(|e| GoogleError::protocol(format!("bad calendar zone {zone:?}: {e}")))?,
        ),
        None => None,
    };
    calendar.access = access_role(opt_str(value, "accessRole"));
    calendar.provenance = provenance(value);
    calendar.native_conferences = native_conferences(value);
    calendar.revisions = revisions(value);
    Ok(calendar)
}

/// Whose calendar a `calendarList` entry is to the account (`google.md`, "Calendar
/// provenance"). Google states it in the calendar's id and the account's `accessRole`:
///
/// - `primary`: the account's own;
/// - `…@import.calendar.google.com`: a calendar added by its `.ics` URL;
/// - `<name>#<kind>@group.v.calendar.google.com`: one Google makes (`en.dutch#holiday@…`,
///   `addressbook#contacts@…` for birthdays);
/// - role `owner`: a calendar the account made (an owner role another user granted looks the same);
/// - a lesser role: another user's calendar, shared with the account.
///
/// An entry with no role keeps the default, the account's own.
fn provenance(value: &Value) -> CalendarProvenance {
    let id = opt_str(value, "id").unwrap_or_default();
    if bool_field(value, "primary") {
        CalendarProvenance::Own
    } else if id.ends_with("@import.calendar.google.com") {
        CalendarProvenance::Subscribed
    } else if id
        .strip_suffix("@group.v.calendar.google.com")
        .is_some_and(|name| name.contains('#'))
    {
        CalendarProvenance::Generated
    } else {
        match opt_str(value, "accessRole") {
            None | Some("owner") => CalendarProvenance::Own,
            Some(_) => CalendarProvenance::Shared,
        }
    }
}

/// The meetings the calendar's server makes itself, from
/// `conferenceProperties.allowedConferenceSolutionTypes`.
///
/// Only `hangoutsMeet` makes one: `eventHangout` and `eventNamedHangout` name the retired
/// classic Hangouts. A Workspace admin can switch Meet off, which leaves the list without it.
fn native_conferences(value: &Value) -> Vec<ConferenceService> {
    let allows_meet = value
        .get("conferenceProperties")
        .and_then(|properties| properties.get("allowedConferenceSolutionTypes"))
        .and_then(Value::as_array)
        .is_some_and(|types| types.iter().any(|t| t == "hangoutsMeet"));
    if allows_meet {
        vec![ConferenceService::GoogleMeet]
    } else {
        Vec::new()
    }
}

/// Maps a `calendarList` entry's `accessRole` to a [`CalendarAccess`].
///
/// Google's roles are different grants, and collapsing any two of them tells a host it may
/// do something the API refuses — or, for `freeBusyReader`, that it may read events it is
/// only allowed to see the busy times of:
///
/// - `owner` — everything, including "the additional ability to see and modify access levels of
///   other users": sharing, and deleting the calendar.
/// - `writer`, `writerWithoutPrivateAccess` — read and write **events**, but not share the calendar
///   or delete it, which stay the owner's. The two differ only in whether a private event's details
///   are visible, which [`CalendarAccess`] does not model.
/// - `reader` — see the events, change nothing.
/// - `freeBusyReader` — see only that time is taken, never the events.
///
/// An absent or unrecognized role reads as `reader`: visible and immutable, which hides a
/// capability rather than inviting a write the API will reject.
fn access_role(role: Option<&str>) -> CalendarAccess {
    match role {
        Some("owner") => CalendarAccess::owner(),
        Some("writer" | "writerWithoutPrivateAccess") => CalendarAccess {
            may_write: true,
            ..CalendarAccess::reader()
        },
        Some("freeBusyReader") => CalendarAccess::free_busy_only(),
        _ => CalendarAccess::reader(),
    }
}

/// Normalizes one Google `event` (a master or a single instance) into an [`Event`]
/// belonging to `calendar` (the bound collection — Google event JSON does not name its
/// own calendar). `default_zone` is the calendar's zone, used when an endpoint omits its
/// own `timeZone`.
///
/// # Errors
///
/// Returns [`GoogleError::Protocol`] on a missing `id`/`iCalUID`, an unparseable
/// time/duration/recurrence, or a malformed field.
pub(crate) fn event_from_json(
    value: &Value,
    calendar: &CalendarId,
    default_zone: Option<&str>,
) -> Result<Event, GoogleError> {
    let raw_id = req_str(value, "id")?;
    let id = crate::cal_id::event_id(calendar.key().as_str(), raw_id)?;
    let uid_raw = opt_str(value, "iCalUID")
        .filter(|u| !u.is_empty())
        .unwrap_or(raw_id);
    let uid =
        Uid::new(uid_raw).map_err(|e| GoogleError::protocol(format!("bad event uid: {e}")))?;

    let start = parse_endpoint(value, "start", default_zone)?;
    let end = parse_endpoint(value, "end", default_zone)?;
    let duration = start
        .duration_until(&end)
        .map_err(|e| GoogleError::protocol(format!("bad event start/end: {e}")))?;

    let mut event = Event::new(id, uid, Memberships::of_one(calendar.clone()), start);
    event.duration = duration;
    opt_str(value, "summary")
        .unwrap_or_default()
        .clone_into(&mut event.title);
    event.description = opt_str(value, "description")
        .filter(|d| !d.is_empty())
        .map(str::to_owned);
    event.status = match opt_str(value, "status") {
        Some("cancelled") => EventStatus::Cancelled,
        Some("tentative") => EventStatus::Tentative,
        _ => EventStatus::Confirmed,
    };
    // Google `transparency` defaults to `opaque` (busy); `transparent` is free.
    event.free_busy_status = match opt_str(value, "transparency") {
        Some("transparent") => FreeBusyStatus::Free,
        _ => FreeBusyStatus::Busy,
    };
    event.privacy = match opt_str(value, "visibility") {
        Some("private") => Privacy::Private,
        Some("confidential") => Privacy::Secret,
        _ => Privacy::Public,
    };
    event.created = datetime(value, "created")?;
    event.updated = datetime(value, "updated")?;
    event.recurrence = recurrence(value, &event.start)?;
    event.participants = participants(value);
    event.locations = locations(value);
    event.conferences = cal_conference::conferences(value);
    add_detected(
        &mut event.conferences,
        &DetectionSources {
            locations: &event.locations,
            description: event.description.as_deref(),
            ..DetectionSources::default()
        },
    );
    event.revisions = revisions(value);
    // Preserve the provider-native payload beside the projection (Google is neither iCal
    // nor JSCalendar, so it rides `extended`, not `raw_ical`/`raw_jscalendar`).
    event.extended.set(RAW_EVENT_KEY, value.clone());
    Ok(event)
}

/// Parses a Google `start`/`end` endpoint into a [`CalendarDateTime`]: a `{ date }` is a
/// zoneless [`Date`](CalendarDateTime::Date); a `{ dateTime, timeZone }` is
/// [`Zoned`](CalendarDateTime::Zoned) with the wall clock (the RFC 3339 value stripped of
/// its offset) in the IANA `timeZone` (falling back to `default_zone`, then UTC).
pub(crate) fn parse_endpoint(
    value: &Value,
    key: &str,
    default_zone: Option<&str>,
) -> Result<CalendarDateTime, GoogleError> {
    let obj = value
        .get(key)
        .ok_or_else(|| GoogleError::protocol(format!("event has no {key}")))?;
    if let Some(date) = opt_str(obj, "date") {
        let parsed: CalendarDate = parse_date(date)
            .ok_or_else(|| GoogleError::protocol(format!("bad all-day {key} {date:?}")))?;
        return Ok(CalendarDateTime::Date(parsed));
    }
    let raw = req_str(obj, "dateTime")?;
    let local: LocalDateTime = strip_offset(raw)
        .parse()
        .map_err(|e| GoogleError::protocol(format!("bad {key} dateTime {raw:?}: {e}")))?;
    let zone_name = opt_str(obj, "timeZone").or(default_zone).unwrap_or("UTC");
    let zone = TimeZoneId::iana(zone_name)
        .map_err(|e| GoogleError::protocol(format!("bad IANA zone {zone_name:?}: {e}")))?;
    Ok(CalendarDateTime::Zoned { local, zone })
}

/// The wall-clock portion of an RFC 3339 date-time: everything before the timezone
/// designator (`Z`, `+hh:mm`, or `-hh:mm` after the `T`). The date's own hyphens are left
/// intact by only scanning the part after `T`.
fn strip_offset(s: &str) -> &str {
    if let Some(t) = s.find('T') {
        let time = &s[t + 1..];
        if let Some(off) = time.find(['+', '-', 'Z', 'z']) {
            return &s[..t + 1 + off];
        }
    }
    s
}

/// Parses a `YYYY-MM-DD` all-day date.
fn parse_date(s: &str) -> Option<CalendarDate> {
    let mut parts = s.split('-');
    let y = parts.next()?.parse().ok()?;
    let m = parts.next()?.parse().ok()?;
    let d = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    CalendarDate::new(y, m, d).ok()
}

/// The event's recurrence, read off the `recurrence` array — which is **raw iCalendar
/// lines**, whatever else the rest of this API is.
///
/// `RRULE`/`EXRULE` go through the shared series rule parser (a UTC `UNTIL` read in the series'
/// zone); `EXDATE`/`RDATE` become overrides, which is what they are: a date the series does not
/// produce, or one it produces on top of the rule. Both are parsed by `engine-ical`, because the
/// engine has one iCalendar parser and a second one here would eventually disagree with it.
///
/// Returns `None` when the event is not recurring.
fn recurrence(value: &Value, start: &CalendarDateTime) -> Result<Option<Recurrence>, GoogleError> {
    let lines = value.get("recurrence").and_then(Value::as_array);
    let Some(lines) = lines else {
        return Ok(None);
    };
    let mut recurrence = Recurrence::default();
    for line in lines.iter().filter_map(Value::as_str) {
        if let Some(rule) = line.strip_prefix("RRULE:") {
            recurrence.rules.push(
                parse_series_rrule(rule, start)
                    .map_err(|e| GoogleError::protocol(format!("bad RRULE: {e}")))?,
            );
        } else if let Some(rule) = line.strip_prefix("EXRULE:") {
            recurrence.excluded_rules.push(
                parse_series_rrule(rule, start)
                    .map_err(|e| GoogleError::protocol(format!("bad EXRULE: {e}")))?,
            );
        } else if starts_with_property(line, "EXDATE") {
            for at in parse_recurrence_dates(line) {
                recurrence
                    .overrides
                    .insert(local_of(&at), RecurrenceOverride::Excluded);
            }
        } else if starts_with_property(line, "RDATE") {
            // An empty patch is RFC 8984's "this instance happens, unmodified" — the
            // JSCalendar spelling of an RDATE.
            for at in parse_recurrence_dates(line) {
                recurrence
                    .overrides
                    .entry(local_of(&at))
                    .or_insert_with(|| RecurrenceOverride::Patch(PatchObject::default()));
            }
        }
    }
    Ok((!recurrence.rules.is_empty()).then_some(recurrence))
}

/// Whether a `recurrence` line states the named property — allowing for the parameters an
/// `EXDATE` usually carries (`EXDATE;TZID=Europe/Amsterdam:…`), which a plain `starts_with`
/// on `"EXDATE:"` would miss.
fn starts_with_property(line: &str, name: &str) -> bool {
    line.len() > name.len()
        && line[..name.len()].eq_ignore_ascii_case(name)
        && matches!(line.as_bytes()[name.len()], b':' | b';')
}

/// The organizer (role owner) plus every attendee — **one participant per address**.
///
/// Google names the same person twice whenever the organizer is also a guest: the
/// `organizer` object, and an `attendees[]` entry marked `"organizer": true`. That is the
/// ordinary self-organized meeting *and* the organizer of an invitation the account
/// received. The projection is JSCalendar-shaped — one participant per address carrying a
/// *set* of roles, the rule `engine-ical`'s `party` module applies to iCalendar's separate
/// `ORGANIZER`/`ATTENDEE` properties — so the two become one participant holding the
/// `owner` role and the attendee entry's answer.
///
/// The answer must come from the attendee entry, because that is the one an RSVP writes:
/// Google starts even the organizer's own entry at `needsAction` and moves it on
/// `events.patch`. A separate organizer participant fixed at `accepted` would leave a host
/// that looks its own address up reading an acceptance it never gave, whatever it had
/// answered (live-proven — `tests/fixtures/README.md`).
fn participants(value: &Value) -> Vec<Participant> {
    let mut out: Vec<Participant> = Vec::new();
    if let Some((addr, name)) = value.get("organizer").and_then(address) {
        let mut organizer = Participant::attendee(&addr);
        organizer.name = name;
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
        if let Some((addr, name)) = address(attendee) {
            let entry = attendee_from_json(attendee, &addr, name);
            match out.iter_mut().find(|p| {
                p.email
                    .as_deref()
                    .is_some_and(|known| known.eq_ignore_ascii_case(&addr))
            }) {
                Some(existing) => merge_attendee(existing, entry),
                None => out.push(entry),
            }
        }
    }
    out
}

/// Folds an `attendees[]` entry into the participant already carrying that address (the
/// organizer): the roles union, and the attendee entry wins on everything it states —
/// it is what the server updates when the invitation is answered.
fn merge_attendee(existing: &mut Participant, entry: Participant) {
    existing.roles.extend(entry.roles);
    existing.participation_status = entry.participation_status;
    existing.expect_reply = entry.expect_reply;
    existing.name = entry.name.or_else(|| existing.name.take());
    existing.kind = entry.kind.or_else(|| existing.kind.take());
}

/// One Google attendee → a [`Participant`], mapping `optional`/`resource` to a role and
/// `responseStatus` to a participation status.
fn attendee_from_json(attendee: &Value, addr: &str, name: Option<String>) -> Participant {
    let mut participant = Participant::attendee(addr);
    participant.name = name;
    participant.roles = if bool_field(attendee, "optional") {
        [ParticipantRole::Optional].into_iter().collect()
    } else {
        [ParticipantRole::Attendee].into_iter().collect()
    };
    if bool_field(attendee, "resource") {
        participant.kind = Some(ParticipantKind::Resource);
    }
    participant.participation_status = match opt_str(attendee, "responseStatus") {
        Some("accepted") => ParticipationStatus::Accepted,
        Some("declined") => ParticipationStatus::Declined,
        Some("tentative") => ParticipationStatus::Tentative,
        _ => ParticipationStatus::NeedsAction,
    };
    participant
}

/// A Google person object (`{ email, displayName? }`) → `(address, name?)`, or `None`
/// without an email.
fn address(person: &Value) -> Option<(String, Option<String>)> {
    let addr = opt_str(person, "email").filter(|a| !a.is_empty())?;
    Some((
        addr.to_owned(),
        opt_str(person, "displayName").map(str::to_owned),
    ))
}

/// The event's physical location (Google's single `location` string).
fn locations(value: &Value) -> Vec<Location> {
    opt_str(value, "location")
        .filter(|l| !l.is_empty())
        .map(|name| vec![Location::named(name)])
        .unwrap_or_default()
}

/// The revision tokens Google supplies: the `etag` (Google exposes no separate change
/// key).
fn revisions(value: &Value) -> RevisionTokens {
    RevisionTokens {
        etag: opt_str(value, "etag").map(ETag::new),
        ..RevisionTokens::none()
    }
}

#[cfg(test)]
#[path = "cal_normalize_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "cal_visibility_tests.rs"]
mod visibility_tests;

#[cfg(test)]
#[path = "cal_provenance_tests.rs"]
mod provenance_tests;
