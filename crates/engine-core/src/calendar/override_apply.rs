//! Reading an override patch back onto its series: the occurrence as the override makes it.
//!
//! The counterpart of [`OverrideBuilder`](super::OverrideBuilder): the builder writes the
//! JSCalendar keys an occurrence changed, and this reads the same keys onto a copy of the
//! master. A key it does not know (a deep JSON-pointer path a JMAP server handed over, a
//! property the projection has no field for) is named in [`Overridden::unread`] rather than
//! guessed at.

use serde_json::Value;

use super::{Event, EventStatus, FreeBusyStatus, Privacy, RecurrenceOverride, jscalendar};
use crate::{
    patch::PatchObject,
    time::{
        CalendarDate, CalendarDateTime, Duration, LocalDateTime, TimeZoneId, resolve_zone_name,
    },
};

/// One overridden occurrence of a series.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Overridden {
    /// The occurrence: the master with the override applied, its
    /// [`recurrence_id`](Event::recurrence_id) set and no [`recurrence`](Event::recurrence) of
    /// its own.
    pub event: Event,
    /// The patch paths this could not apply, in order.
    pub unread: Vec<String>,
}

impl Event {
    /// The occurrence originally at `recurrence_id`, as its override makes it, or `None` when
    /// the series has no override there or the override excludes it.
    #[must_use]
    pub fn overridden(&self, recurrence_id: &LocalDateTime) -> Option<Overridden> {
        let patch = match self.recurrence.as_ref()?.overrides.get(recurrence_id)? {
            RecurrenceOverride::Excluded => return None,
            RecurrenceOverride::Patch(patch) => patch,
        };
        let mut event = self.clone();
        event.recurrence = None;
        event.recurrence_id = Some(in_form_of(&self.start, *recurrence_id));
        event.start = in_form_of(&self.start, *recurrence_id);
        let unread = apply(&mut event, patch);
        Some(Overridden { event, unread })
    }
}

/// `local` in the form of `like`: its zone, no zone, or (all-day) its date.
fn in_form_of(like: &CalendarDateTime, local: LocalDateTime) -> CalendarDateTime {
    match like {
        CalendarDateTime::Date(_) => CalendarDateTime::Date(date_of(local)),
        CalendarDateTime::Floating(_) => CalendarDateTime::Floating(local),
        CalendarDateTime::Zoned { zone, .. } => CalendarDateTime::Zoned {
            local,
            zone: zone.clone(),
        },
    }
}

fn date_of(local: LocalDateTime) -> CalendarDate {
    CalendarDate::new(local.year(), local.month(), local.day())
        .unwrap_or_else(|_| unreachable!("a LocalDateTime always holds a valid date"))
}

/// Applies each path of `patch` to `event`, answering the ones it could not.
fn apply(event: &mut Event, patch: &PatchObject) -> Vec<String> {
    let mut unread = Vec::new();
    for (path, value) in patch.iter() {
        if !apply_one(event, patch, path, value) {
            unread.push(path.clone());
        }
    }
    unread
}

/// Applies one path, or answers `false` when it is not one this reads (or its value is not
/// the JSCalendar type the path takes).
fn apply_one(event: &mut Event, patch: &PatchObject, key: &str, value: &Value) -> bool {
    let text = || value.as_str().map(str::to_owned);
    match key {
        "start" => start(event, patch.get("timeZone"), value).is_some(),
        // Read with `start`; on its own it re-zones the original slot.
        "timeZone" => {
            patch.get("start").is_some() || start(event, Some(value), &Value::Null).is_some()
        }
        "duration" => set(
            &mut event.duration,
            text().and_then(|d| d.parse::<Duration>().ok()),
        ),
        "title" => set(&mut event.title, text()),
        "description" => match value {
            Value::Null => {
                event.description = None;
                true
            }
            _ => set(&mut event.description, text().map(Some)),
        },
        "status" => set(
            &mut event.status,
            text().map(|s| EventStatus::from_wire(&s)),
        ),
        "freeBusyStatus" => set(
            &mut event.free_busy_status,
            text().map(|s| FreeBusyStatus::from_wire(&s)),
        ),
        "privacy" => set(&mut event.privacy, text().map(|s| Privacy::from_wire(&s))),
        "priority" => set(
            &mut event.priority,
            value.as_u64().and_then(|p| u8::try_from(p).ok()),
        ),
        "locations" => set(&mut event.locations, jscalendar::read_locations(value)),
        "participants" => set(
            &mut event.participants,
            jscalendar::read_participants(value),
        ),
        "alerts" => set(&mut event.alerts, jscalendar::read_alerts(value)),
        "useDefaultAlerts" => set(&mut event.use_default_alerts, value.as_bool()),
        "categories" => set(&mut event.categories, jscalendar::read_set(value)),
        "keywords" => set(&mut event.keywords, jscalendar::read_set(value)),
        "color" => set(&mut event.color, text().map(Some)),
        _ => false,
    }
}

fn set<T>(field: &mut T, value: Option<T>) -> bool {
    value.map(|value| *field = value).is_some()
}

/// Moves the occurrence to the patch's `start`, read in its `timeZone` when the patch names
/// one (`null` is floating) and in the series' form otherwise.
fn start(event: &mut Event, zone: Option<&Value>, value: &Value) -> Option<()> {
    let local = match value {
        Value::Null => event.start.local().or_else(|| {
            let CalendarDateTime::Date(date) = event.start else {
                return None;
            };
            LocalDateTime::new(date.year(), date.month(), date.day(), 0, 0, 0).ok()
        })?,
        value => value.as_str()?.parse().ok()?,
    };
    event.start = match zone {
        None => in_form_of(&event.start, local),
        Some(Value::Null) => CalendarDateTime::Floating(local),
        Some(zone) if event.start.is_all_day() && zone.is_string() => return None,
        Some(zone) => CalendarDateTime::Zoned {
            local,
            zone: zone_named(zone.as_str()?)?,
        },
    };
    Some(())
}

fn zone_named(name: &str) -> Option<TimeZoneId> {
    resolve_zone_name(name).ok()
}

#[cfg(test)]
#[path = "override_apply_tests.rs"]
mod tests;
