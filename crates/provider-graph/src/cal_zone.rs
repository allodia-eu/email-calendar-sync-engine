//! A timed Graph event in the zone it was authored in.

use engine_core::time::{CalendarDateTime, Duration, TimeZoneId, UtcDateTime, resolve_zone_name};
use engine_recurrence::{is_supported_zone, resolve_instant_in, to_local, zone_transitions};
use serde_json::Value;

use crate::{
    cal_fetch::GRAPH_UTC, cal_normalize::parse_endpoint, error::GraphError, json::opt_str,
};

/// The `{ start, duration }` of a Graph event, a timed one in the zone it was authored in.
///
/// Graph answers every endpoint in the zone the pass asked for (`Prefer: outlook.timezone`),
/// not the one the event was authored in (`originalStartTimeZone`), so a timed event is moved
/// to the same instant in the authoring zone when the bundled tzdb places it. The end follows
/// the start into that zone, because the duration is the wall-clock gap between two values of
/// one zone. A zone the tzdb cannot place (a legacy `tzone://Microsoft/Custom`, an unknown
/// name), one with the offsets of the zone already read in, or a move whose start and wall-clock
/// end do not lead back to the instants read (an endpoint in an hour a DST change repeats or
/// skips) leaves both as read.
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
