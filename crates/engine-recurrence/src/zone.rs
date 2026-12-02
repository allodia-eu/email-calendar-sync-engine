//! The bundled-tzdb bridge: resolve wall-clock times to UTC instants.
//!
//! All of `jiff` is confined to this module. Zones come **only** from the bundled,
//! version-pinned tzdb (the workspace pins `jiff` with `default-features = false` +
//! `tzdb-bundle-always`, so no system path is read). `to_timestamp` and
//! `to_zoned_datetime` use jiff's Compatible disambiguation, which matches RFC 5545's
//! gap/fold handling.

use engine_core::time::{CalendarDate, Duration, LocalDateTime, TimeZoneId, UtcDateTime};
use jiff::{
    SignedDuration, Span, Timestamp, ZonedDateTime,
    civil::{Date, DateTime, Time},
    tz::TimeZone,
};

use crate::ExpandError;

/// A generous upper bound on a duration's nominal-day component, well under jiff's
/// `Span` day limit, so building the span cannot panic.
const MAX_DURATION_DAYS: i64 = 3_660_000;

/// Resolves an IANA zone name from the bundled tzdb.
///
/// # Errors
///
/// Returns [`ExpandError::UnsupportedZone`] if the name is absent from the bundle.
pub(crate) fn iana(name: &str) -> Result<TimeZone, ExpandError> {
    TimeZone::get(name).map_err(|_| ExpandError::UnsupportedZone(name.to_owned()))
}

/// The UTC zone (used for all-day values, which are zoneless).
pub(crate) fn utc() -> TimeZone {
    TimeZone::UTC
}

/// Every IANA zone name the bundled tzdb can resolve, sorted.
///
/// Listed straight from the bundled database (and confirmed resolvable through the same
/// [`iana`] path), so it is exactly the set the engine localizes and migrates against —
/// the enumeration counterpart of [`resolve_zone_id`].
pub(crate) fn available() -> Vec<String> {
    let mut names: Vec<String> = jiff::tz::db()
        .available()
        .map(|name| name.as_str().to_owned())
        .filter(|name| iana(name).is_ok())
        .collect();
    names.sort();
    names
}

/// Resolves a [`TimeZoneId`] to a bundled jiff zone, rejecting custom/embedded
/// zones (their expansion needs the iCalendar `VTIMEZONE` parser, a later step).
pub(crate) fn resolve_zone_id(id: &TimeZoneId) -> Result<TimeZone, ExpandError> {
    if id.is_iana() {
        iana(id.as_str())
    } else {
        Err(ExpandError::UnsupportedZone(id.as_str().to_owned()))
    }
}

/// Builds a civil date from engine components.
pub(crate) fn date(year: i32, month: u8, day: u8) -> Result<Date, ExpandError> {
    let year = i16::try_from(year).map_err(|_| ExpandError::OutOfRange)?;
    let month = i8::try_from(month).map_err(|_| ExpandError::OutOfRange)?;
    let day = i8::try_from(day).map_err(|_| ExpandError::OutOfRange)?;
    Date::new(year, month, day).map_err(|_| ExpandError::OutOfRange)
}

/// The civil date of a [`LocalDateTime`].
pub(crate) fn local_date(local: LocalDateTime) -> Result<Date, ExpandError> {
    date(local.year(), local.month(), local.day())
}

/// The civil date of an all-day [`CalendarDate`].
pub(crate) fn calendar_date(value: CalendarDate) -> Result<Date, ExpandError> {
    date(value.year(), value.month(), value.day())
}

/// Midnight (00:00:00) — the start-of-day time used to resolve an all-day
/// [`CalendarDate`] to an instant in a display zone.
pub(crate) fn midnight() -> Time {
    Time::midnight()
}

/// The civil time-of-day of a [`LocalDateTime`].
pub(crate) fn local_time(local: LocalDateTime) -> Result<Time, ExpandError> {
    let hour = i8::try_from(local.hour()).map_err(|_| ExpandError::OutOfRange)?;
    let minute = i8::try_from(local.minute()).map_err(|_| ExpandError::OutOfRange)?;
    let second = i8::try_from(local.second()).map_err(|_| ExpandError::OutOfRange)?;
    let nanos = i32::try_from(local.nanosecond()).map_err(|_| ExpandError::OutOfRange)?;
    Time::new(hour, minute, second, nanos).map_err(|_| ExpandError::OutOfRange)
}

/// Resolves a wall-clock instant in `zone` to a UTC instant.
///
/// # Errors
///
/// Returns [`ExpandError::OutOfRange`] if the value falls outside representable
/// time.
pub(crate) fn resolve(zone: &TimeZone, dt: DateTime) -> Result<UtcDateTime, ExpandError> {
    let instant = zone.to_timestamp(dt).map_err(|_| ExpandError::OutOfRange)?;
    timestamp_to_utc(instant)
}

/// Resolves a wall-clock start in `zone` plus a duration into `(start, end)` UTC
/// instants. The duration's nominal days are added in calendar time (DST-aware),
/// its time component in absolute time (`Duration`).
///
/// # Errors
///
/// Returns [`ExpandError::OutOfRange`] if a value falls outside representable time.
pub(crate) fn resolve_range(
    zone: &TimeZone,
    dt: DateTime,
    duration: Duration,
) -> Result<(UtcDateTime, UtcDateTime), ExpandError> {
    let start = zone
        .to_zoned_datetime(dt)
        .map_err(|_| ExpandError::OutOfRange)?;
    let end = add_duration(&start, duration)?;
    Ok((
        timestamp_to_utc(start.timestamp())?,
        timestamp_to_utc(end.timestamp())?,
    ))
}

/// Adds a [`Duration`] to a zoned start: nominal days in calendar time, the time
/// component in absolute time.
fn add_duration(start: &ZonedDateTime, duration: Duration) -> Result<ZonedDateTime, ExpandError> {
    if duration.is_zero() {
        return Ok(start.clone());
    }
    let days = i64::try_from(duration.days()).map_err(|_| ExpandError::OutOfRange)?;
    if days > MAX_DURATION_DAYS {
        return Err(ExpandError::OutOfRange);
    }
    let seconds = i64::try_from(duration.seconds()).map_err(|_| ExpandError::OutOfRange)?;
    let nanos = i32::try_from(duration.nanoseconds()).map_err(|_| ExpandError::OutOfRange)?;
    let mut zoned = start.clone();
    if days != 0 {
        zoned = zoned
            .checked_add(Span::new().days(days))
            .map_err(|_| ExpandError::OutOfRange)?;
    }
    if seconds != 0 || nanos != 0 {
        zoned = zoned
            .checked_add(SignedDuration::new(seconds, nanos))
            .map_err(|_| ExpandError::OutOfRange)?;
    }
    Ok(zoned)
}

/// Combines a civil date and time-of-day into a civil date-time.
pub(crate) fn at(date: Date, time: Time) -> DateTime {
    DateTime::from_parts(date, time)
}

/// The wall clock `instant` shows as in `zone` — the read-side inverse of
/// [`resolve`].
///
/// Truncates to whole seconds: a grid places an occurrence by its local date and
/// minute, and [`LocalDateTime`] carries no sub-second component here.
///
/// # Errors
///
/// Returns [`ExpandError::OutOfRange`] if the instant falls outside representable
/// time.
pub(crate) fn to_local(
    zone: &TimeZone,
    instant: UtcDateTime,
) -> Result<LocalDateTime, ExpandError> {
    let civil = zone.to_datetime(utc_to_timestamp(instant)?);
    let component = |value: i8| u8::try_from(value).map_err(|_| ExpandError::OutOfRange);
    LocalDateTime::new(
        civil.year().into(),
        component(civil.month())?,
        component(civil.day())?,
        component(civil.hour())?,
        component(civil.minute())?,
        component(civil.second())?,
    )
    .map_err(|_| ExpandError::OutOfRange)
}

/// The transitions deciding `zone`'s offset over `[from, until]`
/// ([`crate::zone_transitions`]).
///
/// # Errors
///
/// Returns [`ExpandError::OutOfRange`] if an instant falls outside representable time.
pub(crate) fn transitions(
    zone: &TimeZone,
    from: UtcDateTime,
    until: UtcDateTime,
) -> Result<Vec<crate::ZoneTransition>, ExpandError> {
    let from = utc_to_timestamp(from)?;
    let until = utc_to_timestamp(until)?;
    let one_second = SignedDuration::from_secs(1);
    // `preceding` is strictly before its argument, so a transition exactly at `from` counts.
    let after_from = from
        .checked_add(one_second)
        .map_err(|_| ExpandError::OutOfRange)?;
    let first = zone.preceding(after_from).next();
    let start = first
        .as_ref()
        .map_or(from, jiff::tz::TimeZoneTransition::timestamp);
    let mut found = Vec::new();
    if first.is_none() {
        let info = zone.to_offset_info(from);
        found.push(crate::ZoneTransition {
            at: timestamp_to_utc(from)?,
            offset_before: info.offset().seconds(),
            offset_after: info.offset().seconds(),
            abbreviation: info.abbreviation().to_owned(),
            is_dst: info.dst().is_dst(),
        });
    }
    let rest = first.into_iter().chain(
        zone.following(start)
            .take_while(|transition| transition.timestamp() <= until),
    );
    for transition in rest {
        let before = transition
            .timestamp()
            .checked_sub(one_second)
            .map_err(|_| ExpandError::OutOfRange)?;
        found.push(crate::ZoneTransition {
            at: timestamp_to_utc(transition.timestamp())?,
            offset_before: zone.to_offset(before).seconds(),
            offset_after: transition.offset().seconds(),
            abbreviation: transition.abbreviation().to_owned(),
            is_dst: transition.dst().is_dst(),
        });
    }
    Ok(found)
}

/// Parses an engine [`UtcDateTime`] into a jiff [`Timestamp`] through its canonical
/// `…Z` text form — the inverse of [`timestamp_to_utc`], and the only bridge into
/// jiff's instant type, so the round-trip stays lossless in one place.
fn utc_to_timestamp(instant: UtcDateTime) -> Result<Timestamp, ExpandError> {
    instant
        .to_string()
        .parse()
        .map_err(|_| ExpandError::OutOfRange)
}

/// Renders a jiff [`Timestamp`] as an engine [`UtcDateTime`], preserving
/// sub-second precision via the canonical `…Z` text form.
fn timestamp_to_utc(ts: Timestamp) -> Result<UtcDateTime, ExpandError> {
    let z = TimeZone::UTC.to_datetime(ts);
    let text = if z.subsec_nanosecond() == 0 {
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
            z.year(),
            z.month(),
            z.day(),
            z.hour(),
            z.minute(),
            z.second()
        )
    } else {
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:09}Z",
            z.year(),
            z.month(),
            z.day(),
            z.hour(),
            z.minute(),
            z.second(),
            z.subsec_nanosecond()
        )
    };
    text.parse().map_err(ExpandError::from)
}

#[cfg(test)]
mod tests {
    use jiff::{
        Timestamp,
        tz::{Offset, TimeZone},
    };

    /// [`crate::tzdata_version`] reads `jiff_tzdb::VERSION` from the engine's own `jiff-tzdb`
    /// dependency, while zones resolve through the copy `jiff` bundles. A `jiff` major bump
    /// that moves to a semver-incompatible `jiff-tzdb` leaves two copies in the lockfile, and
    /// every occurrence would then record one release while expanding under another. So every
    /// zone of the recorded copy must be the zone `jiff` resolves.
    #[test]
    fn the_recorded_tzdb_is_the_one_zones_resolve_through() {
        for name in jiff_tzdb::available() {
            let (canonical, data) = jiff_tzdb::get(name).expect("listed zone");
            let recorded = TimeZone::tzif(canonical, data).expect("bundled TZif parses");
            let resolved = super::iana(name).expect("a bundled zone resolves");
            if resolved == TimeZone::UTC {
                // jiff answers a UTC name with its built-in zone rather than the TZif entry,
                // so the entry must be UTC itself: no transitions, offset zero.
                assert!(
                    recorded.following(Timestamp::MIN).next().is_none(),
                    "{name}"
                );
                assert_eq!(
                    recorded.to_offset(Timestamp::UNIX_EPOCH),
                    Offset::UTC,
                    "{name}"
                );
            } else {
                assert_eq!(resolved, recorded, "{name}");
            }
        }
    }
}
