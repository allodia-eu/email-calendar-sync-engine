//! Writing a zone out as a `VTIMEZONE` (RFC 5545 §3.6.5), from the engine's bundled tzdb.
//!
//! An iCalendar object must define every `TZID` it uses. The definition is read from the same
//! tzdb the expander resolves through ([`engine_recurrence::zone_transitions`]), so a reader
//! that trusts the definition over the name places every occurrence where the engine does.
//!
//! The definition covers the span asked for and every year after it: the offsets from the
//! transition in effect at its start are listed one by one until the zone settles into rules
//! that repeat each year, and from there each rule is written once with a yearly `RRULE`. A
//! series without an end is then right however far it runs, as far as the tzdb's own
//! prediction goes.

use engine_core::time::{TimeZoneId, UtcDateTime};
use engine_recurrence::{ZoneTransition, zone_transitions};

use crate::{
    error::IcalError,
    format::{escape_text, strip_control},
};

/// How far past the span the tzdb is read, to find the rules a zone repeats each year: enough
/// for each rule to show three times.
const LOOK_AHEAD_SECONDS: u64 = 4 * 366 * 24 * 3600;

/// How far past that the rules found are checked to go on holding.
const CHECK_AHEAD_SECONDS: u64 = 30 * 366 * 24 * 3600;

/// The first transition from which `transitions` repeat yearly through `through_year`, or their
/// length when they never settle.
fn repeating_from(transitions: &[ZoneTransition], through_year: i32) -> usize {
    (0..transitions.len())
        .find(|&start| yearly_rules(&transitions[start..], through_year).is_some())
        .unwrap_or(transitions.len())
}

/// The `VTIMEZONE` lines (unfolded) defining `zone` from `from` on, listing each change up to
/// `until` and each repeating rule after.
///
/// # Errors
///
/// [`IcalError`] for a zone the bundled tzdb does not hold, which cannot be defined, and for an
/// instant outside what it represents.
pub(crate) fn vtimezone_lines(
    zone: &TimeZoneId,
    from: UtcDateTime,
    until: UtcDateTime,
) -> Result<Vec<String>, IcalError> {
    let later = |at: UtcDateTime, seconds: u64| {
        at.checked_add(core::time::Duration::from_secs(seconds))
            .ok_or_else(|| IcalError::new("a time zone span past the representable range"))
    };
    let read = |until: UtcDateTime| {
        zone_transitions(zone, from, until)
            .map_err(|e| IcalError::new(format!("cannot define time zone {}: {e}", zone.as_str())))
    };
    let horizon = later(until.max(from), LOOK_AHEAD_SECONDS)?;
    let checked = later(horizon, CHECK_AHEAD_SECONDS)?;
    let mut transitions = read(horizon)?;
    let mut repeating = repeating_from(&transitions, horizon.year() - 1);
    // Rules that held up to the horizon must go on holding after it: a zone that stops
    // changing (it gave up daylight saving) or changes its rules soon after would otherwise
    // be written as repeating for ever.
    let all = read(checked)?;
    let rules_hold = repeating < transitions.len()
        && yearly_rules(&all[repeating..], checked.year() - 1).is_some();
    if !rules_hold {
        repeating = repeating_from(&all, checked.year() - 1);
        transitions = all;
    }
    let through = if rules_hold { horizon } else { checked };
    let mut lines = vec![
        "BEGIN:VTIMEZONE".to_owned(),
        format!("TZID:{}", strip_control(zone.as_str())),
    ];
    for transition in &transitions[..repeating] {
        lines.extend(observance(transition, None));
    }
    if let Some(rules) = yearly_rules(&transitions[repeating..], through.year() - 1) {
        for (transition, rule) in rules {
            lines.extend(observance(transition, Some(&rule)));
        }
    }
    lines.push("END:VTIMEZONE".to_owned());
    Ok(lines)
}

/// One `STANDARD` or `DAYLIGHT` observance starting at `transition`.
fn observance(transition: &ZoneTransition, rule: Option<&str>) -> Vec<String> {
    let kind = if transition.is_dst {
        "DAYLIGHT"
    } else {
        "STANDARD"
    };
    let onset = Wall::of(transition);
    let mut lines = vec![
        format!("BEGIN:{kind}"),
        format!(
            "DTSTART:{:04}{:02}{:02}T{:02}{:02}{:02}",
            onset.year, onset.month, onset.day, onset.hour, onset.minute, onset.second
        ),
        format!("TZOFFSETFROM:{}", offset(transition.offset_before)),
        format!("TZOFFSETTO:{}", offset(transition.offset_after)),
    ];
    if let Some(rule) = rule {
        lines.push(format!("RRULE:{rule}"));
    }
    if !transition.abbreviation.is_empty() {
        lines.push(format!(
            "TZNAME:{}",
            escape_text(&strip_control(&transition.abbreviation))
        ));
    }
    lines.push(format!("END:{kind}"));
    lines
}

/// A UTC offset as `±HHMM`, or `±HHMMSS` when it has seconds (RFC 5545 §3.3.14).
fn offset(seconds: i32) -> String {
    let sign = if seconds < 0 { '-' } else { '+' };
    let seconds = seconds.unsigned_abs();
    let (hours, minutes, rest) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if rest == 0 {
        format!("{sign}{hours:02}{minutes:02}")
    } else {
        format!("{sign}{hours:02}{minutes:02}{rest:02}")
    }
}

/// The wall clock a transition happens at, read in the offset before it: the time an
/// observance's `DTSTART` names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Wall {
    year: i32,
    month: u8,
    day: u8,
    hour: u8,
    minute: u8,
    second: u8,
}

impl Wall {
    fn of(transition: &ZoneTransition) -> Self {
        let shift =
            core::time::Duration::from_secs(u64::from(transition.offset_before.unsigned_abs()));
        let local = if transition.offset_before < 0 {
            transition.at.checked_sub(shift)
        } else {
            transition.at.checked_add(shift)
        }
        .unwrap_or(transition.at);
        Self {
            year: local.year(),
            month: local.month(),
            day: local.day(),
            hour: local.hour(),
            minute: local.minute(),
            second: local.second(),
        }
    }

    /// Which weekdays of its month this is, as `RRULE` `BYDAY` ordinals: the nth from the
    /// start, and `-1` when it is also the last.
    fn ordinals(self) -> Vec<i8> {
        let nth = i8::try_from((self.day - 1) / 7 + 1).unwrap_or(5);
        let mut ordinals = vec![nth];
        if self.day + 7 > days_in_month(self.year, self.month) {
            ordinals.push(-1);
        }
        ordinals
    }
}

/// The yearly `RRULE` for each recurring change in `transitions`, with the first transition
/// it starts at, when every transition there repeats one of them a year after the last:
/// the same offsets and name, on the same weekday of the same month at the same wall clock.
/// `None` when they do not, when no rule has shown at least twice, or when one stops before
/// `through_year`.
fn yearly_rules(
    transitions: &[ZoneTransition],
    through_year: i32,
) -> Option<Vec<(&ZoneTransition, String)>> {
    let mut rules: Vec<(&ZoneTransition, Wall, Vec<i8>, i32)> = Vec::new();
    for transition in transitions {
        let wall = Wall::of(transition);
        let same_change = |first: &ZoneTransition| {
            first.offset_before == transition.offset_before
                && first.offset_after == transition.offset_after
                && first.is_dst == transition.is_dst
                && first.abbreviation == transition.abbreviation
        };
        match rules.iter_mut().find(|(first, ..)| same_change(first)) {
            Some((_, first, ordinals, last_year)) => {
                let repeats = wall.year == *last_year + 1
                    && (wall.month, wall.hour, wall.minute, wall.second)
                        == (first.month, first.hour, first.minute, first.second)
                    && weekday(wall) == weekday(*first);
                if !repeats {
                    return None;
                }
                ordinals.retain(|ordinal| wall.ordinals().contains(ordinal));
                if ordinals.is_empty() {
                    return None;
                }
                *last_year = wall.year;
            }
            None => rules.push((transition, wall, wall.ordinals(), wall.year)),
        }
    }
    let shown_twice = |(first, .., last_year): &(&ZoneTransition, Wall, Vec<i8>, i32)| {
        *last_year > Wall::of(first).year && *last_year >= through_year
    };
    if rules.is_empty() || !rules.iter().all(shown_twice) {
        return None;
    }
    Some(
        rules
            .into_iter()
            .map(|(first, wall, ordinals, _)| {
                let ordinal = if ordinals.contains(&-1) {
                    -1
                } else {
                    ordinals[0]
                };
                let day = ["SU", "MO", "TU", "WE", "TH", "FR", "SA"][usize::from(weekday(wall))];
                (
                    first,
                    format!("FREQ=YEARLY;BYMONTH={};BYDAY={ordinal}{day}", wall.month),
                )
            })
            .collect(),
    )
}

/// The weekday of a date, Sunday being 0 (Sakamoto's method).
fn weekday(wall: Wall) -> u8 {
    const OFFSETS: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let year = if wall.month < 3 {
        wall.year - 1
    } else {
        wall.year
    };
    let day = (year + year.div_euclid(4) - year.div_euclid(100)
        + year.div_euclid(400)
        + OFFSETS[usize::from(wall.month - 1)]
        + i32::from(wall.day))
    .rem_euclid(7);
    u8::try_from(day).unwrap_or(0)
}

fn days_in_month(year: i32, month: u8) -> u8 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

#[cfg(test)]
#[path = "vtimezone_tests.rs"]
mod tests;
