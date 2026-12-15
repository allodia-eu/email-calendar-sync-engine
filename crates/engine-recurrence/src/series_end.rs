//! When a series' last occurrence ends: what a caller tells a service that expires a meeting
//! after its end, so a meeting made for a series outlives every occurrence of it.

use engine_core::{
    calendar::{Recurrence, RecurrenceBound, RecurrenceOverride},
    ids::ProviderKey,
    time::{CalendarDate, CalendarDateTime, Duration, Horizon, TimeZoneId, UtcDateTime},
};
use jiff::civil::Date;

use crate::{
    ExpandError,
    expand::{Materializer, patch_start},
    rule, tzdata_version, zone,
};

/// The cap on dates generated per rule while finding the last one, the expander's own.
const INSTANCE_CAP: usize = 100_000;

/// Days added either side of the dates a series names, so that an occurrence whose zone puts its
/// instant on a neighbouring UTC day still falls in the window it is expanded over.
const MARGIN_DAYS: i64 = 2;

/// When the last occurrence of the event starting at `start` and lasting `duration` ends, for
/// `recurrence` as an event's [`Recurrence`] holds it, or `None` when a rule recurs forever and
/// the series has no last occurrence.
///
/// An event that does not recur, or a series whose every occurrence is excluded, ends at
/// `start + duration`. Overrides count as [`crate::expand`] counts them: an excluded or cancelled
/// instance is not the last one, and a moved or added instance is, if it ends last. Floating
/// times resolve through `host_zone`.
///
/// # Errors
///
/// [`crate::expand`]'s: an out-of-subset rule, an unresolvable zone, a malformed override, an
/// unrepresentable date, or more instances than its safety cap.
pub fn series_end(
    start: &CalendarDateTime,
    duration: Duration,
    recurrence: Option<&Recurrence>,
    host_zone: &TimeZoneId,
) -> Result<Option<UtcDateTime>, ExpandError> {
    let materializer = |horizon: Horizon| Materializer {
        start,
        duration,
        horizon,
        host_zone,
        key: ProviderKey::new("series-end").expect("the key is not empty"),
        version: tzdata_version(),
    };
    let first = start_date(start)?;
    let own_end = |horizon: Horizon| -> Result<Option<UtcDateTime>, ExpandError> {
        Ok(materializer(horizon).single()?.map(|(_, end)| end))
    };
    let around_first = window(first, first)?;
    let Some(recurrence) = recurrence.filter(|recurrence| !recurrence.rules.is_empty()) else {
        return own_end(around_first);
    };
    if recurrence
        .rules
        .iter()
        .any(|rule| rule.bound == RecurrenceBound::Unbounded)
    {
        return Ok(None);
    }
    let (mut earliest, mut latest) = (first, first);
    for rule in &recurrence.rules {
        if let Some(last) = rule::occurrence_dates(first, rule, Date::MAX, INSTANCE_CAP)?
            .last()
            .copied()
        {
            latest = latest.max(last);
        }
    }
    for date in override_dates(recurrence)? {
        earliest = earliest.min(date);
        latest = latest.max(date);
    }
    let rows = materializer(window(earliest, latest)?).recurring(recurrence)?;
    match rows.iter().map(|row| row.end).max() {
        Some(end) => Ok(Some(end)),
        None => own_end(around_first),
    }
}

/// The civil date a series starts on, in whichever zone its start is written.
fn start_date(start: &CalendarDateTime) -> Result<Date, ExpandError> {
    match start {
        CalendarDateTime::Date(date) => zone::calendar_date(*date),
        CalendarDateTime::Floating(local) | CalendarDateTime::Zoned { local, .. } => {
            zone::local_date(*local)
        }
    }
}

/// The dates every override names: the instance it replaces, and the start it moves it to.
fn override_dates(recurrence: &Recurrence) -> Result<Vec<Date>, ExpandError> {
    let mut dates = Vec::new();
    for (rid, over) in &recurrence.overrides {
        dates.push(zone::local_date(*rid)?);
        // A malformed start is the expansion's to refuse, with the instance it names.
        if let RecurrenceOverride::Patch(patch) = over
            && let Ok(Some(moved)) = patch_start(patch)
        {
            dates.push(zone::local_date(moved)?);
        }
    }
    Ok(dates)
}

/// The whole UTC days from `earliest` to `latest`, widened by [`MARGIN_DAYS`] either side.
fn window(earliest: Date, latest: Date) -> Result<Horizon, ExpandError> {
    let day = |date: Date, days: i64| -> Result<CalendarDate, ExpandError> {
        let moved = date
            .checked_add(jiff::Span::new().days(days))
            .map_err(|_| ExpandError::OutOfRange)?;
        let out_of_range = |_| ExpandError::OutOfRange;
        CalendarDate::new(
            i32::from(moved.year()),
            u8::try_from(moved.month()).map_err(out_of_range)?,
            u8::try_from(moved.day()).map_err(out_of_range)?,
        )
        .map_err(ExpandError::from)
    };
    Horizon::days(day(earliest, -MARGIN_DAYS)?, day(latest, MARGIN_DAYS + 1)?)
        .map_err(ExpandError::from)
}
