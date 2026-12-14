//! Writing a whole event as one calendar object resource: the event a source that holds no
//! iCalendar (Microsoft Graph, Google Calendar's API, JMAP's JSCalendar) gives a host to store
//! elsewhere, export as `.ics`, or hand out as a download.
//!
//! The document states everything the projection holds that iCalendar can carry: the master
//! `VEVENT` with its rules and exclusions, one `RECURRENCE-ID` `VEVENT` per overridden
//! occurrence, a `VTIMEZONE` for every zone it names, and its reminders. What it cannot carry is
//! named in [`EventIcal::left_out`], never dropped in silence.
//!
//! An event read from iCalendar keeps its own bytes ([`ical_document`]): the projection is lossy
//! (`calendar-semantics.md`), so writing it out again would lose what the source held beyond it.

use engine_core::{
    calendar::{Event, EventKind, RecurrenceOverride},
    patch::PatchObject,
    raw::RawIcal,
    time::UtcDateTime,
};

use crate::{
    error::IcalError,
    export_vevent::{Spans, push_once, recurrence_lines, vevent_lines},
    format::fold_line,
    import::without_method,
    vtimezone::vtimezone_lines,
};

/// The `PRODID` of every document this crate writes.
pub(crate) const PRODID: &str = "-//PIM Sync Engine//EN";

/// One event as iCalendar, with what the document could not carry.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct EventIcal {
    /// The calendar object resource: one `VCALENDAR` holding the event and its overrides.
    pub ical: RawIcal,
    /// What the event holds that the document does not, as paths into its JSCalendar-shaped
    /// projection (`keywords`,
    /// `recurrenceOverrides/2026-01-05T09:00:00/participants/p1/participationStatus`), in order.
    /// Empty when the document carries all of it, and always for preserved bytes.
    pub left_out: Vec<String>,
}

/// The iCalendar to store `event` as: the bytes it was read from when it came from iCalendar
/// (CalDAV, an invitation), else [`serialize_event`].
///
/// Those bytes are the document as it was read, with its `METHOD` dropped as a stored object
/// has none (RFC 4791 §4.1): not the projection after a host's edits to the event, which a
/// host that changed the projection must write with [`serialize_event`].
///
/// An event read from JSCalendar (JMAP) is serialized from its projection, like any other that
/// holds no iCalendar: an override JMAP handed over as a deep patch it cannot apply is named
/// in [`EventIcal::left_out`].
///
/// # Errors
///
/// As [`serialize_event`].
pub fn ical_document(event: &Event, now: UtcDateTime) -> Result<EventIcal, IcalError> {
    match &event.raw_ical {
        Some(raw) => Ok(EventIcal {
            ical: RawIcal::new(without_method(raw.as_str())),
            left_out: Vec::new(),
        }),
        None => serialize_event(event, now),
    }
}

/// Writes `event` (a master with its overrides folded in, or a single event) as one calendar
/// object resource (RFC 5545, RFC 4791 §4.1).
///
/// `DTSTAMP` is when the event last changed (`updated`, else `created`), so the same event
/// always writes the same bytes; `now` stands in only for an event that says neither.
///
/// # Errors
///
/// [`IcalError`] for an event in a zone the bundled tzdb does not hold, which no `VTIMEZONE` can be
/// written for (an event a source read in UTC for want of its zone has none: see
/// [`Event::source_zone`], which `left_out` names as `timeZone`), and for a rule
/// iCalendar cannot state as it is (a non-Gregorian `RSCALE`).
pub fn serialize_event(event: &Event, now: UtcDateTime) -> Result<EventIcal, IcalError> {
    let stamp = event.updated.or(event.created).unwrap_or(now);
    let mut left_out = master_left_out(event);
    let mut spans = Spans::default();
    let mut vevents = vec![vevent_lines(event, stamp, &mut spans, "", &mut left_out)?];
    if let Some(recurrence) = &event.recurrence {
        let last = vevents.len() - 1;
        let alarms_at = vevents[last]
            .iter()
            .position(|line| line == "BEGIN:VALARM")
            .unwrap_or(vevents[last].len() - 1);
        let rules = recurrence_lines(event, &mut spans)?;
        vevents[last].splice(alarms_at..alarms_at, rules);
        for (recurrence_id, what) in &recurrence.overrides {
            let RecurrenceOverride::Patch(patch) = what else {
                continue;
            };
            let Some(overridden) = event.overridden(recurrence_id) else {
                continue;
            };
            let prefix = format!("recurrenceOverrides/{recurrence_id}/");
            for path in &overridden.unread {
                push_once(&mut left_out, format!("{prefix}{}", field_path(path)));
            }
            let mut own = Vec::new();
            vevents.push(vevent_lines(
                &overridden.event,
                stamp,
                &mut spans,
                &prefix,
                &mut own,
            )?);
            // What the series left out and the occurrence inherits is named once, with the
            // series; the occurrence names only what it states itself.
            for path in own {
                let field = path.strip_prefix(&prefix).unwrap_or(&path);
                if !left_out.iter().any(|known| known == field) || stated_by(patch, field) {
                    push_once(&mut left_out, path);
                }
            }
        }
    }

    let mut lines = vec![
        "BEGIN:VCALENDAR".to_owned(),
        "VERSION:2.0".to_owned(),
        format!("PRODID:{PRODID}"),
    ];
    for (zone, (from, until)) in spans.zones() {
        lines.extend(vtimezone_lines(zone, *from, *until)?);
    }
    lines.extend(vevents.into_iter().flatten());
    lines.push("END:VCALENDAR".to_owned());
    let text: String = lines.iter().map(|line| fold_line(line, "\r\n")).collect();
    Ok(EventIcal {
        ical: RawIcal::new(text),
        left_out,
    })
}

/// Whether `patch` states the property `field` itself, at any depth.
fn stated_by(patch: &PatchObject, field: &str) -> bool {
    patch
        .iter()
        .any(|(path, _)| path.split('/').next() == Some(field))
}

/// A patch path as field names only. A segment after a set's name is a member (a category,
/// a keyword) and one after a map's name is a server-chosen id; neither is kept, so a path
/// names no content.
fn field_path(path: &str) -> String {
    let mut parts = path.split('/');
    let head = parts.next().unwrap_or_default();
    match head {
        "participants" | "alerts" | "locations" | "virtualLocations" | "links" => {
            match parts.nth(1) {
                Some(field) => format!("{head}/{field}"),
                None => head.to_owned(),
            }
        }
        _ => head.to_owned(),
    }
}

/// What the master holds that iCalendar has no property for.
fn master_left_out(event: &Event) -> Vec<String> {
    let mut left_out = Vec::new();
    if event.kind != EventKind::Default {
        left_out.push("kind".to_owned());
    }
    if event.source_zone.is_some() {
        left_out.push("timeZone".to_owned());
    }
    if !event.keywords.is_empty() {
        left_out.push("keywords".to_owned());
    }
    if event
        .recurrence
        .as_ref()
        .is_some_and(|recurrence| !recurrence.excluded_rules.is_empty())
    {
        left_out.push("excludedRecurrenceRules".to_owned());
    }
    left_out
}

#[cfg(test)]
#[path = "export_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "export_series_tests.rs"]
mod series_tests;
