//! A Graph event's start and end in the zone the pass asked for, then in the one it was authored
//! in.

use engine_core::time::{CalendarDateTime, Duration, TimeZoneId, UtcDateTime, resolve_zone_name};
use engine_recurrence::{is_supported_zone, resolve_instant_in, to_local, zone_transitions};
use serde_json::{Value, json};

use crate::{
    cal_fetch::GRAPH_UTC,
    cal_normalize::parse_endpoint,
    error::GraphError,
    json::{bool_field, opt_str},
};

/// Rewrites a delta entry whose `start` and `end` are given in UTC to the form `Prefer:
/// outlook.timezone="<asked>"` asks for, so every reader after it meets one form.
///
/// `calendarView/delta` gives a `seriesMaster`, a `singleInstance` and an `exception` as
/// `{ "dateTime": "…Z", "timeZone": "tzone://Microsoft/Utc" }` whatever zone is asked for
/// (`graph.md`, "Calendar"). The trailing `Z` marks that form; an entry without it is left alone,
/// and so is one that cannot be read, for its reader to refuse.
///
/// An all-day event's dates are those of its UTC midnights, in no zone. A timed event becomes the
/// same instants on `asked`'s wall clock. Where that clock cannot hold them (an endpoint in an
/// hour a DST change repeats, a zone the tzdb does not place) they stay in UTC, which can.
pub(crate) fn read_as_asked(entry: &mut Value, asked: &str) {
    let all_day = bool_field(entry, "isAllDay");
    let mut read = json!({});
    for key in ["start", "end"] {
        let Some(wall) = entry
            .get(key)
            .and_then(|endpoint| opt_str(endpoint, "dateTime"))
            .and_then(|at| at.strip_suffix('Z'))
        else {
            return;
        };
        let zone = if all_day { asked } else { "UTC" };
        read[key] = json!({ "dateTime": wall, "timeZone": zone });
    }
    if !all_day && let Some((start, end)) = on_clock_of(&read, asked) {
        read["start"] = json!({ "dateTime": start, "timeZone": asked });
        read["end"] = json!({ "dateTime": end, "timeZone": asked });
    }
    for key in ["start", "end"] {
        entry[key] = read[key].take();
    }
}

/// The wall clocks of `event`'s start and end in `zone`, when they lead back to its instants.
fn on_clock_of(event: &Value, zone: &str) -> Option<(String, String)> {
    let zone = resolve_zone_name(zone).ok()?;
    let start = parse_endpoint(event, "start", false).ok()?;
    let end = parse_endpoint(event, "end", false).ok()?;
    let (start, duration) = moved(&start, &end, &zone)?;
    let wall = |at: &CalendarDateTime| match at {
        CalendarDateTime::Zoned { local, .. } => Some(local.to_string()),
        _ => None,
    };
    Some((wall(&start)?, wall(&start.checked_add(duration).ok()?)?))
}

/// The `{ start, duration }` of a Graph event, a timed one in the zone it was authored in.
///
/// Every endpoint is in the zone the pass asked for (`Prefer: outlook.timezone`,
/// [`read_as_asked`]), not the one the event was authored in (`originalStartTimeZone`), so a timed
/// event is moved to the same instant in the authoring zone when the bundled tzdb places it. The
/// end follows the start into that zone, because the duration is the wall-clock gap between two
/// values of one zone. A zone the tzdb cannot place (a legacy `tzone://Microsoft/Custom`, an
/// unknown name), one with the offsets of the zone already read in, or a move whose start and
/// wall-clock end do not lead back to the instants read (an endpoint in an hour a DST change
/// repeats or skips) leaves both as read.
///
/// # Errors
///
/// [`GraphError::Protocol`] for a missing or unparseable endpoint or an end before the start.
pub(crate) fn parse_span(
    value: &Value,
    all_day: bool,
) -> Result<(CalendarDateTime, Duration), GraphError> {
    let start = parse_endpoint(value, "start", all_day)?;
    let end = parse_endpoint(value, "end", all_day)?;
    if let Some(moved) = authoring_zone(value, &start).and_then(|zone| moved(&start, &end, &zone)) {
        return Ok(moved);
    }
    let duration = start
        .duration_until(&end)
        .map_err(|e| GraphError::protocol(format!("bad event start/end: {e}")))?;
    Ok((start, duration))
}

/// `start` and the span to `end` in `zone`, when the moved start and the moved start plus that
/// wall-clock span resolve to the instants read.
fn moved(
    start: &CalendarDateTime,
    end: &CalendarDateTime,
    zone: &TimeZoneId,
) -> Option<(CalendarDateTime, Duration)> {
    let (moved_start, moved_end) = (in_zone(start, zone)?, in_zone(end, zone)?);
    let duration = moved_start.duration_until(&moved_end).ok()?;
    let instant = |value: &CalendarDateTime| resolve_instant_in(value, zone).ok();
    let read = |value: &CalendarDateTime| match value {
        CalendarDateTime::Zoned { zone: from, .. } => resolve_instant_in(value, from).ok(),
        _ => None,
    };
    let faithful = instant(&moved_start).is_some_and(|at| Some(at) == read(start))
        && instant(&moved_start.checked_add(duration).ok()?)
            .is_some_and(|at| Some(at) == read(end));
    faithful.then_some((moved_start, duration))
}

/// The zone `event` was authored in, when it is one the bundled tzdb places and not one with the
/// offsets of the zone `read` is in.
fn authoring_zone(event: &Value, read: &CalendarDateTime) -> Option<TimeZoneId> {
    let CalendarDateTime::Zoned { zone, .. } = read else {
        return None;
    };
    let name = opt_str(event, "originalStartTimeZone")?;
    let name = if name == GRAPH_UTC { "UTC" } else { name };
    let authored = resolve_zone_name(name).ok().filter(is_supported_zone)?;
    let instant = resolve_instant_in(read, zone).ok()?;
    (*zone != authored && !same_offsets(zone, &authored, instant)).then_some(authored)
}

/// `read` as the same instant in `zone`.
fn in_zone(read: &CalendarDateTime, zone: &TimeZoneId) -> Option<CalendarDateTime> {
    let CalendarDateTime::Zoned { zone: from, .. } = read else {
        return None;
    };
    let local = to_local(resolve_instant_in(read, from).ok()?, zone).ok()?;
    Some(CalendarDateTime::Zoned {
        local,
        zone: zone.clone(),
    })
}

/// How far past an event `same_offsets` looks for two zones to part ways.
const SAME_OFFSETS_FOR: core::time::Duration = core::time::Duration::from_hours(2 * 366 * 24);

/// Whether `a` and `b` keep the same offsets from `instant` for the next two years.
///
/// A Windows name maps to one IANA zone of its territory (`W. Europe Standard Time` is
/// `Europe/Berlin`), so an event read in `Europe/Amsterdam` and authored in that name is not
/// moved: both zones have the same rules, and the host's own name is the better one.
fn same_offsets(a: &TimeZoneId, b: &TimeZoneId, instant: UtcDateTime) -> bool {
    let Some(until) = instant.checked_add(SAME_OFFSETS_FOR) else {
        return false;
    };
    let rules = |zone| {
        zone_transitions(zone, instant, until).map(|steps| {
            steps
                .into_iter()
                .enumerate()
                // The first step is the one in force at `instant`; when it began is history.
                .map(|(i, step)| ((i > 0).then_some(step.at), step.offset_after))
                .collect::<Vec<_>>()
        })
    };
    matches!((rules(a), rules(b)), (Ok(a), Ok(b)) if a == b)
}

#[cfg(test)]
#[path = "cal_zone_tests.rs"]
mod tests;
