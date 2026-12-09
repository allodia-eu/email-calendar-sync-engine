//! `VFREEBUSY` as a scheduling request and its reply (RFC 5545 §3.6.4, §3.8.2.6; RFC 5546
//! §3.3; RFC 6638 §5).
//!
//! A CalDAV server answers "when are these people busy" to a `VFREEBUSY` with `METHOD:REQUEST`
//! posted to the organiser's scheduling Outbox ([`build_free_busy_request`]), and returns one
//! `VFREEBUSY` per attendee ([`parse_free_busy_reply`]). Imports still refuse `VFREEBUSY`
//! (`import.rs`): this is a query, not stored data.

use engine_core::{
    calendar::{BusyKind, BusyPeriod, UtcRange},
    raw::RawIcal,
    time::UtcDateTime,
};
use engine_provider::{FreeBusyQuery, SchedulingIdentity};

use crate::{
    component::{Component, parse_components},
    error::IcalError,
    format::{fold_line, format_utc, strip_control},
    scheduling_write::organiser_line,
    unfold::ContentLine,
    value::{parse_duration, parse_utc},
};

/// Writes the `VFREEBUSY` request for `query`, asked by `organiser` (RFC 6638 §5, RFC 5546
/// §3.3): `METHOD:REQUEST`, the range as `DTSTART`/`DTEND` in UTC, the organiser, and one bare
/// `ATTENDEE` per address, in asking order.
///
/// `uid` is an opaque identifier of this request and `stamp` the caller's `DTSTAMP`:
/// engine-core time types cannot read the clock, so the stamp is stated, not sampled. The
/// server requires `organiser` to be an address of the Outbox's owner (RFC 6638 §5.1).
#[must_use]
pub fn build_free_busy_request(
    organiser: &SchedulingIdentity,
    query: &FreeBusyQuery,
    uid: &str,
    stamp: UtcDateTime,
) -> RawIcal {
    let mut lines = vec![
        "BEGIN:VCALENDAR".to_owned(),
        "VERSION:2.0".to_owned(),
        "PRODID:-//PIM Sync Engine//EN".to_owned(),
        "METHOD:REQUEST".to_owned(),
        "BEGIN:VFREEBUSY".to_owned(),
        format!("UID:{}", strip_control(uid)),
        format!("DTSTAMP:{}", format_utc(stamp)),
        format!("DTSTART:{}", format_utc(query.range().start())),
        format!("DTEND:{}", format_utc(query.range().end())),
        organiser_line(organiser),
    ];
    lines.extend(
        query
            .addresses()
            .iter()
            .map(|address| format!("ATTENDEE:mailto:{address}")),
    );
    lines.push("END:VFREEBUSY".to_owned());
    lines.push("END:VCALENDAR".to_owned());
    RawIcal::new(
        lines
            .iter()
            .map(|line| fold_line(line, "\r\n"))
            .collect::<String>(),
    )
}

/// What one attendee's `VFREEBUSY` reply says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FreeBusyReply {
    /// The span the reply covers (`DTSTART`/`DTEND`), when it states one in UTC. A server that
    /// states none left the window to the request.
    pub window: Option<UtcRange>,
    /// The busy periods, as the server listed them: not sorted, clipped or merged
    /// ([`normalise_periods`](engine_core::calendar::normalise_periods) does that).
    pub periods: Vec<BusyPeriod>,
}

/// Reads a `VFREEBUSY` reply (RFC 5545 §3.8.2.6).
///
/// Every `FREEBUSY` property of every `VFREEBUSY` contributes its comma-separated `PERIOD`s,
/// each as `start/end` or `start/duration`, with the `FBTYPE` parameter (default `BUSY`):
/// `BUSY` is [`BusyKind::Busy`], `BUSY-TENTATIVE` is [`BusyKind::Tentative`],
/// `BUSY-UNAVAILABLE` is [`BusyKind::Unavailable`], and `FREE` is no period at all. An unknown
/// `FBTYPE` is read as `BUSY`, as RFC 5545 §3.2.9 requires: an unreadable answer never makes
/// somebody look free. A malformed or empty period is skipped, not fatal.
///
/// # Errors
///
/// [`IcalError`] when the text has no `VFREEBUSY`.
pub fn parse_free_busy_reply(text: &str) -> Result<FreeBusyReply, IcalError> {
    let roots = parse_components(text);
    let mut found = Vec::new();
    for root in &roots {
        collect_free_busy(root, &mut found);
    }
    let first = found
        .first()
        .ok_or_else(|| IcalError::new("reply has no VFREEBUSY"))?;
    let window = window_of(first);
    let periods = found
        .iter()
        .flat_map(|component| component.all_properties("FREEBUSY"))
        .flat_map(periods_of)
        .collect();
    Ok(FreeBusyReply { window, periods })
}

fn collect_free_busy<'a>(component: &'a Component, found: &mut Vec<&'a Component>) {
    if component.name == "VFREEBUSY" {
        found.push(component);
    }
    for child in &component.children {
        collect_free_busy(child, found);
    }
}

fn window_of(component: &Component) -> Option<UtcRange> {
    let start = parse_utc(component.value("DTSTART")?).ok()?;
    let end = parse_utc(component.value("DTEND")?).ok()?;
    UtcRange::new(start, end).ok()
}

fn periods_of(line: &ContentLine) -> Vec<BusyPeriod> {
    let Some(kind) = kind_of(line.param("FBTYPE")) else {
        return Vec::new();
    };
    line.value
        .split(',')
        .filter_map(|period| span_of(period.trim()))
        .map(|span| BusyPeriod::new(span, kind.clone()))
        .collect()
}

/// The kind an `FBTYPE` names, or `None` for `FREE`.
fn kind_of(fbtype: Option<&str>) -> Option<BusyKind> {
    match fbtype.map(str::to_ascii_uppercase).as_deref() {
        Some("FREE") => None,
        Some("BUSY-TENTATIVE") => Some(BusyKind::Tentative),
        Some("BUSY-UNAVAILABLE") => Some(BusyKind::Unavailable),
        _ => Some(BusyKind::Busy),
    }
}

/// A `PERIOD`: `start/end` or `start/duration`, start in UTC.
fn span_of(period: &str) -> Option<UtcRange> {
    let (start, rest) = period.split_once('/')?;
    let start = parse_utc(start).ok()?;
    let end = if rest.contains(['P', 'p']) {
        let length = parse_duration(rest).ok()?;
        let seconds = length
            .days()
            .checked_mul(86_400)?
            .checked_add(length.seconds())?;
        start.checked_add(core::time::Duration::new(seconds, length.nanoseconds()))?
    } else {
        parse_utc(rest).ok()?
    };
    UtcRange::new(start, end).ok()
}

#[cfg(test)]
#[path = "free_busy_tests.rs"]
mod tests;
