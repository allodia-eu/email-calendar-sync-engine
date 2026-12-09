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
use engine_provider::{CalendarAddress, FreeBusyQuery, SchedulingIdentity};

use crate::{
    component::{Component, parse_components},
    error::IcalError,
    export::PRODID,
    format::{fold_line, format_utc, strip_control},
    scheduling_write::{bare_attendee_line, organiser_line},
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
///
/// # Errors
///
/// [`IcalError`] when `uid` holds nothing but control characters (or is empty): a request with
/// no `UID` is not a valid object.
pub fn build_free_busy_request(
    organiser: &SchedulingIdentity,
    query: &FreeBusyQuery,
    uid: &str,
    stamp: UtcDateTime,
) -> Result<RawIcal, IcalError> {
    let uid = strip_control(uid);
    if uid.is_empty() {
        return Err(IcalError::new("a free/busy request needs a UID"));
    }
    let mut lines = vec![
        "BEGIN:VCALENDAR".to_owned(),
        "VERSION:2.0".to_owned(),
        format!("PRODID:{PRODID}"),
        "METHOD:REQUEST".to_owned(),
        "BEGIN:VFREEBUSY".to_owned(),
        format!("UID:{uid}"),
        format!("DTSTAMP:{}", format_utc(stamp)),
        format!("DTSTART:{}", format_utc(query.range().start())),
        format!("DTEND:{}", format_utc(query.range().end())),
        organiser_line(organiser),
    ];
    lines.extend(
        query
            .addresses()
            .iter()
            .map(|address| bare_attendee_line(address.as_str())),
    );
    lines.push("END:VFREEBUSY".to_owned());
    lines.push("END:VCALENDAR".to_owned());
    Ok(RawIcal::new(
        lines
            .iter()
            .map(|line| fold_line(line, "\r\n"))
            .collect::<String>(),
    ))
}

/// What one `VFREEBUSY` of a reply says: one attendee's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FreeBusyReply {
    /// Whose busy times these are (`ATTENDEE`), where the component names one.
    pub attendee: Option<CalendarAddress>,
    /// The span the reply covers (`DTSTART`/`DTEND`, which a reply must state in UTC, RFC 5546
    /// §3.3.2). Free means only "no period inside it".
    pub window: UtcRange,
    /// The busy periods, as the server listed them: not sorted, clipped or merged
    /// ([`normalise_periods`](engine_core::calendar::normalise_periods) does that).
    pub periods: Vec<BusyPeriod>,
}

/// Reads a `VFREEBUSY` reply (RFC 5545 §3.8.2.6): one [`FreeBusyReply`] per `VFREEBUSY`
/// component, in order, so a schedule response carrying one per attendee is attributed per
/// person.
///
/// Every `FREEBUSY` property contributes its comma-separated `PERIOD`s, each as `start/end` or
/// `start/duration`, with the `FBTYPE` parameter (default `BUSY`): `BUSY` is
/// [`BusyKind::Busy`], `BUSY-TENTATIVE` is [`BusyKind::Tentative`], `BUSY-UNAVAILABLE` is
/// [`BusyKind::Unavailable`], and `FREE` is no period at all (and is not read further). An
/// unknown `FBTYPE` is read as `BUSY`, as RFC 5545 §3.2.9 requires. A period of zero length
/// covers no time and is dropped.
///
/// **A period that cannot be read fails the whole reply**, never reads as free: a period that
/// is garbage, floating or zoned (periods are UTC), inverted, or has a bad duration.
///
/// # Errors
///
/// [`IcalError`] when the text has no `VFREEBUSY`, a component lacks a UTC, forward
/// `DTSTART`/`DTEND`, its `ATTENDEE` is not an address, or a busy period is unreadable.
pub fn parse_free_busy_reply(text: &str) -> Result<Vec<FreeBusyReply>, IcalError> {
    let roots = parse_components(text);
    let mut found = Vec::new();
    for root in &roots {
        collect_free_busy(root, &mut found);
    }
    if found.is_empty() {
        return Err(IcalError::new("reply has no VFREEBUSY"));
    }
    found.into_iter().map(reply_of).collect()
}

fn reply_of(component: &Component) -> Result<FreeBusyReply, IcalError> {
    let window = window_of(component)?;
    let attendee = match component.value("ATTENDEE") {
        None => None,
        Some(value) => {
            let value = value.trim();
            let address = value
                .get(..7)
                .filter(|scheme| scheme.eq_ignore_ascii_case("mailto:"))
                .map_or(value, |_| &value[7..]);
            Some(
                CalendarAddress::parse(address)
                    .map_err(|_| IcalError::new("VFREEBUSY ATTENDEE is not an address"))?,
            )
        }
    };
    let mut periods = Vec::new();
    for line in component.all_properties("FREEBUSY") {
        periods.extend(periods_of(line)?);
    }
    Ok(FreeBusyReply {
        attendee,
        window,
        periods,
    })
}

fn collect_free_busy<'a>(component: &'a Component, found: &mut Vec<&'a Component>) {
    if component.name == "VFREEBUSY" {
        found.push(component);
    }
    for child in &component.children {
        collect_free_busy(child, found);
    }
}

fn window_of(component: &Component) -> Result<UtcRange, IcalError> {
    let instant = |name: &str| {
        let line = component
            .property(name)
            .ok_or_else(|| IcalError::new(format!("VFREEBUSY has no {name}")))?;
        if line.param("TZID").is_some() {
            return Err(IcalError::new(format!("VFREEBUSY {name} is not UTC")));
        }
        parse_utc(&line.value)
    };
    UtcRange::new(instant("DTSTART")?, instant("DTEND")?)
        .map_err(|_| IcalError::new("VFREEBUSY window does not run forward"))
}

fn periods_of(line: &ContentLine) -> Result<Vec<BusyPeriod>, IcalError> {
    let Some(kind) = kind_of(line.param("FBTYPE")) else {
        return Ok(Vec::new());
    };
    if line.param("TZID").is_some() {
        return Err(IcalError::new("FREEBUSY period is not UTC"));
    }
    let mut periods = Vec::new();
    for period in line.value.split(',') {
        if let Some(span) = span_of(period.trim())? {
            periods.push(BusyPeriod::new(span, kind.clone()));
        }
    }
    Ok(periods)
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

/// A `PERIOD`: `start/end` or `start/duration`, start in UTC. `None` for a period that covers
/// no time.
fn span_of(period: &str) -> Result<Option<UtcRange>, IcalError> {
    let unreadable = || IcalError::new("unreadable FREEBUSY period");
    let (start, rest) = period.split_once('/').ok_or_else(unreadable)?;
    let start = parse_utc(start)?;
    let end = if rest.contains(['P', 'p']) {
        let length = parse_duration(rest)?;
        let seconds = length
            .days()
            .checked_mul(86_400)
            .and_then(|days| days.checked_add(length.seconds()))
            .ok_or_else(unreadable)?;
        start
            .checked_add(core::time::Duration::new(seconds, length.nanoseconds()))
            .ok_or_else(unreadable)?
    } else {
        parse_utc(rest)?
    };
    match start.cmp(&end) {
        core::cmp::Ordering::Equal => Ok(None),
        core::cmp::Ordering::Greater => Err(unreadable()),
        core::cmp::Ordering::Less => UtcRange::new(start, end)
            .map(Some)
            .map_err(|_| unreadable()),
    }
}

#[cfg(test)]
#[path = "free_busy_tests.rs"]
mod tests;
