//! One `VEVENT` of an exported event ([`crate::export`]): the properties a master and an
//! overridden occurrence share, and the master's recurrence lines.
//!
//! An override `VEVENT` restates every property of its occurrence, not only what changed: in
//! RFC 5545 an overridden instance *is* that component (§3.8.4.4), so a reader other than this
//! engine takes a property left off it as absent there.

use std::collections::BTreeMap;

use engine_core::{
    calendar::{
        Event, EventStatus, FreeBusyStatus, Privacy, RecurrenceBound, RecurrenceOverride,
        RecurrenceRule,
    },
    time::{CalendarDateTime, Horizon, LocalDateTime, TimeZoneId, UtcDateTime},
};
use engine_provider::DraftRecurrence;

use crate::{
    alarm::alarm_lines,
    conference_write::conference_lines,
    error::IcalError,
    format::{date_time_line, escape_text, format_utc, strip_control, token},
    patch::rrule_value,
    scheduling_write::participant_lines,
};

/// The instants each zone is used at, so its `VTIMEZONE` covers them.
#[derive(Debug, Default)]
pub(crate) struct Spans(BTreeMap<TimeZoneId, (UtcDateTime, UtcDateTime)>);

impl Spans {
    /// Notes `value`, when it is in a zone a `VTIMEZONE` defines (not UTC, which is written
    /// with `Z`).
    fn note(&mut self, value: &CalendarDateTime) -> Result<(), IcalError> {
        let CalendarDateTime::Zoned { zone, .. } = value else {
            return Ok(());
        };
        if *zone == TimeZoneId::utc() {
            return Ok(());
        }
        let instant = engine_recurrence::resolve_instant(value)
            .map_err(|e| IcalError::new(format!("cannot place {}: {e}", zone.as_str())))?
            .ok_or_else(|| IcalError::new("a zoned value without an instant"))?;
        self.note_instant(zone, instant);
        Ok(())
    }

    fn note_instant(&mut self, zone: &TimeZoneId, instant: UtcDateTime) {
        let span = self.0.entry(zone.clone()).or_insert((instant, instant));
        span.0 = span.0.min(instant);
        span.1 = span.1.max(instant);
    }

    /// Each zone with the first and last instant it is used at.
    pub(crate) fn zones(&self) -> impl Iterator<Item = (&TimeZoneId, &(UtcDateTime, UtcDateTime))> {
        self.0.iter()
    }
}

/// The lines of one `VEVENT` stating `event`: a master, or (with its `recurrence_id`) one
/// overridden occurrence. `prefix` places a path in `left_out` under the occurrence.
pub(crate) fn vevent_lines(
    event: &Event,
    stamp: UtcDateTime,
    spans: &mut Spans,
    prefix: &str,
    left_out: &mut Vec<String>,
) -> Result<Vec<String>, IcalError> {
    let end = event
        .start
        .checked_add(event.duration)
        .map_err(|e| IcalError::new(format!("an event that cannot end: {e}")))?;
    spans.note(&event.start)?;
    spans.note(&end)?;
    let mut lines = vec![
        "BEGIN:VEVENT".to_owned(),
        format!("UID:{}", strip_control(event.uid.as_str())),
        format!("DTSTAMP:{}", format_utc(stamp)),
    ];
    if let Some(recurrence_id) = &event.recurrence_id {
        spans.note(recurrence_id)?;
        lines.push(date_time_line("RECURRENCE-ID", recurrence_id));
    }
    lines.push(date_time_line("DTSTART", &event.start));
    lines.push(date_time_line("DTEND", &end));
    if !event.title.is_empty() {
        lines.push(format!("SUMMARY:{}", escape_text(&event.title)));
    }
    if let Some(description) = &event.description {
        lines.push(format!("DESCRIPTION:{}", escape_text(description)));
    }
    lines.extend(location_lines(event, prefix, left_out));
    lines.extend(status_lines(event));
    if !event.categories.is_empty() {
        let categories: Vec<String> = event.categories.iter().map(|c| escape_text(c)).collect();
        lines.push(format!("CATEGORIES:{}", categories.join(",")));
    }
    if let Some(color) = &event.color {
        lines.push(format!("COLOR:{}", strip_control(color)));
    }
    if let Some(created) = event.created {
        lines.push(format!("CREATED:{}", format_utc(created)));
    }
    if let Some(updated) = event.updated {
        lines.push(format!("LAST-MODIFIED:{}", format_utc(updated)));
    }
    for participant in &event.participants {
        let party = participant_lines(participant);
        if party.is_empty() {
            push_once(left_out, format!("{prefix}participants"));
        }
        lines.extend(party);
    }
    for conference in &event.conferences {
        lines.extend(conference_lines(conference));
    }
    if event.use_default_alerts {
        left_out.push(format!("{prefix}useDefaultAlerts"));
    }
    let reminder = if event.title.is_empty() {
        "Reminder"
    } else {
        event.title.as_str()
    };
    for alert in &event.alerts {
        match alarm_lines(alert, reminder) {
            Some(alarm) => lines.extend(alarm),
            None => push_once(left_out, format!("{prefix}alerts")),
        }
    }
    lines.push("END:VEVENT".to_owned());
    Ok(lines)
}

/// `LOCATION`, one per event (RFC 5545 §3.8.1.7): several are joined, as Outlook joins them,
/// and named in `left_out` since they no longer read back as several. A sole location's
/// coordinates are its `GEO`.
fn location_lines(event: &Event, prefix: &str, left_out: &mut Vec<String>) -> Vec<String> {
    let names: Vec<&str> = event
        .locations
        .iter()
        .filter_map(|location| location.name.as_deref())
        .collect();
    let mut lines = Vec::new();
    if !names.is_empty() {
        lines.push(format!("LOCATION:{}", escape_text(&names.join("; "))));
    }
    if event.locations.len() > 1 {
        left_out.push(format!("{prefix}locations"));
    }
    if let [location] = event.locations.as_slice()
        && let Some(geo) = location
            .coordinates
            .as_deref()
            .and_then(|uri| uri.strip_prefix("geo:"))
            .and_then(|point| point.split_once(','))
    {
        lines.push(format!(
            "GEO:{};{}",
            strip_control(geo.0),
            strip_control(geo.1.split([',', ';']).next().unwrap_or_default())
        ));
    }
    lines
}

/// `STATUS`, `TRANSP`, `CLASS`, `PRIORITY` and `SEQUENCE`, each left off at its default.
fn status_lines(event: &Event) -> Vec<String> {
    let mut lines = Vec::new();
    let status = match &event.status {
        EventStatus::Confirmed => Some("CONFIRMED".to_owned()),
        EventStatus::Cancelled => Some("CANCELLED".to_owned()),
        EventStatus::Tentative => Some("TENTATIVE".to_owned()),
        EventStatus::Other(other) => token(other),
    };
    lines.extend(status.map(|status| format!("STATUS:{status}")));
    if event.free_busy_status == FreeBusyStatus::Free {
        lines.push("TRANSP:TRANSPARENT".to_owned());
    } else {
        lines.push("TRANSP:OPAQUE".to_owned());
    }
    let class = match &event.privacy {
        Privacy::Public => None,
        Privacy::Private => Some("PRIVATE".to_owned()),
        Privacy::Secret => Some("CONFIDENTIAL".to_owned()),
        Privacy::Other(other) => token(other),
    };
    lines.extend(class.map(|class| format!("CLASS:{class}")));
    if (1..=9).contains(&event.priority) {
        lines.push(format!("PRIORITY:{}", event.priority));
    }
    if event.sequence > 0 {
        lines.push(format!("SEQUENCE:{}", event.sequence));
    }
    lines
}

pub(crate) fn push_once(left_out: &mut Vec<String>, path: String) {
    if !left_out.contains(&path) {
        left_out.push(path);
    }
}

/// The master's `RRULE`s, `RDATE`s and `EXDATE`s.
pub(crate) fn recurrence_lines(event: &Event, spans: &mut Spans) -> Result<Vec<String>, IcalError> {
    let Some(recurrence) = &event.recurrence else {
        return Ok(Vec::new());
    };
    let mut lines = Vec::new();
    for rule in &recurrence.rules {
        lines.push(format!(
            "RRULE:{}",
            rrule_value(&draft(rule, &event.start, spans)?, &event.start)?
        ));
    }
    for (recurrence_id, what) in &recurrence.overrides {
        let slot = in_form_of(&event.start, *recurrence_id);
        match what {
            RecurrenceOverride::Excluded => {
                spans.note(&slot)?;
                lines.push(date_time_line("EXDATE", &slot));
            }
            RecurrenceOverride::Patch(_) if !is_rule_instance(event, &slot) => {
                spans.note(&slot)?;
                lines.push(date_time_line("RDATE", &slot));
            }
            RecurrenceOverride::Patch(_) => {}
        }
    }
    Ok(lines)
}

/// The rule as a draft recurrence, its wall-clock `UNTIL` resolved through the series' zone
/// when RFC 5545 needs it in UTC, which also extends the zone's span to it.
fn draft(
    rule: &RecurrenceRule,
    start: &CalendarDateTime,
    spans: &mut Spans,
) -> Result<DraftRecurrence, IcalError> {
    let (RecurrenceBound::Until(until), CalendarDateTime::Zoned { zone, .. }) =
        (&rule.bound, start)
    else {
        return Ok(DraftRecurrence::new(rule.clone()));
    };
    let value = CalendarDateTime::Zoned {
        local: *until,
        zone: zone.clone(),
    };
    let instant = engine_recurrence::resolve_instant(&value)
        .map_err(|e| IcalError::new(format!("cannot place the series' end: {e}")))?
        .ok_or_else(|| IcalError::new("a zoned value without an instant"))?;
    spans.note(&value)?;
    Ok(DraftRecurrence::ending_at(rule.clone(), instant))
}

/// `local` in the form of `like`: its zone, no zone, or (all-day) its date.
fn in_form_of(like: &CalendarDateTime, local: LocalDateTime) -> CalendarDateTime {
    match like {
        CalendarDateTime::Date(_) => CalendarDateTime::Date(
            engine_core::time::CalendarDate::new(local.year(), local.month(), local.day())
                .unwrap_or_else(|_| unreachable!("a LocalDateTime always holds a valid date")),
        ),
        CalendarDateTime::Floating(_) => CalendarDateTime::Floating(local),
        CalendarDateTime::Zoned { zone, .. } => CalendarDateTime::Zoned {
            local,
            zone: zone.clone(),
        },
    }
}

/// Whether the series' rules make an occurrence at `recurrence_id`, which an override can then
/// name; one they do not make is an added occurrence, which RFC 5545 states with an `RDATE`.
/// Answered by the expander, through the same tzdb; a rule it cannot expand is taken to make
/// it, as is any slot of a series without rules.
fn is_rule_instance(event: &Event, slot: &CalendarDateTime) -> bool {
    let Some(recurrence) = &event.recurrence else {
        return true;
    };
    if recurrence.rules.is_empty() {
        return false;
    }
    let utc = TimeZoneId::utc();
    let Ok(instant) = engine_recurrence::resolve_instant_in(slot, &utc) else {
        return true;
    };
    let second = core::time::Duration::from_secs(1);
    let (Some(before), Some(after)) = (instant.checked_sub(second), instant.checked_add(second))
    else {
        return true;
    };
    let Ok(horizon) = Horizon::new(before, after) else {
        return true;
    };
    let mut rules_only = event.clone();
    if let Some(recurrence) = &mut rules_only.recurrence {
        recurrence.overrides.clear();
    }
    engine_recurrence::expand(&rules_only, &horizon, &utc)
        .map_or(true, |rows| rows.iter().any(|row| row.start == instant))
}
