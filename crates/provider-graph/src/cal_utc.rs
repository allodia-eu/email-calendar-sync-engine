//! A series master in a zone no reader can place, read as the same instants in UTC.
//!
//! Graph will not take such a zone in `Prefer: outlook.timezone`, but gives the series' start and
//! end in UTC exactly, working the offset out from the zone it keeps. The pattern and the
//! occurrence ids stay in the series' own zone, so the UTC reading is the series only when the
//! first occurrence falls on the same date in both: then, read in UTC, its weekdays, its last
//! date and the dates of its changed and removed occurrences are the same days. When it does not,
//! the series keeps the zone's name, which the expander refuses, rather than being drawn on the
//! wrong days. An all-day series has no zone to read in and keeps its own dates.
//!
//! The series now repeats at one UTC time of day. Across a daylight-saving change of the zone it
//! left, a later occurrence is an hour off in local time, and one near midnight can land on the
//! previous or the next local day. The series is read and written in UTC only.

use serde_json::Value;

/// Whether the series' first occurrence is on one date in its own zone (`range.startDate`) and
/// in UTC (`start` of the UTC re-read `doc`).
pub(crate) fn same_date_in_utc(entry: &Value, doc: &Value) -> bool {
    let own = entry
        .pointer("/recurrence/range/startDate")
        .and_then(Value::as_str);
    let utc = doc
        .pointer("/start/dateTime")
        .and_then(Value::as_str)
        .and_then(|time| time.get(..10));
    own.is_some() && own == utc
}

#[cfg(test)]
#[path = "cal_utc_tests.rs"]
mod tests;
