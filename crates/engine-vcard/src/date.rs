//! Dates and timestamps: the model's text forms against each version's.
//!
//! The model holds a date as JSContact does (`YYYY-MM-DD`, `--MM-DD` without a year, `YYYY-MM`),
//! as Graph and Google give one. vCard 4.0 writes dates in ISO 8601's basic form (RFC 6350
//! §4.3.1: `19961022`, `--1022`); 3.0 in its extended form (RFC 2426 §3.1.5: `1996-10-22`),
//! with a date without a year in Apple's form (`X-APPLE-OMIT-YEAR`), the one 3.0 clients read.

use engine_core::{contact::VcardVersion, time::UtcDateTime};

use crate::{escape::escape, line::Params};

/// The year Apple's 3.0 form puts on a date without one.
const OMITTED_YEAR: &str = "1604";

/// A date read from a `BDAY`, `ANNIVERSARY` or `DEATHDATE` value, in the model's form. A value
/// in neither ISO form (`VALUE=text`, "circa 1800") is kept as it is.
pub(crate) fn read(value: &str, params: &Params) -> String {
    let value = value.trim();
    let date = value.split_once('T').map_or(value, |(date, _)| date);
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    let iso = match date.len() {
        8 if digits(date) => format!("{}-{}-{}", &date[..4], &date[4..6], &date[6..]),
        6 if date.starts_with("--") && digits(&date[2..]) => {
            format!("--{}-{}", &date[2..4], &date[4..])
        }
        _ => date.to_owned(),
    };
    if params.get("X-APPLE-OMIT-YEAR").is_some()
        && let Some(rest) = iso.get(4..).filter(|rest| rest.starts_with('-'))
    {
        return format!("-{rest}");
    }
    if iso.len() == date.len() && !is_date(&iso) {
        return value.to_owned();
    }
    iso
}

/// The value and parameters a model date is written with in `version`.
pub(crate) fn write(date: &str, version: VcardVersion) -> (String, Option<String>) {
    if !is_date(date) {
        return (escape(date), Some("VALUE=text".into()));
    }
    let v4 = version >= VcardVersion::V4;
    match date.strip_prefix("--") {
        // A month alone (`--12`) or a day alone (`---10`) has one form in both versions.
        Some(part) if part.len() < 5 => (date.to_owned(), None),
        Some(month_day) if v4 => (format!("--{}", month_day.replace('-', "")), None),
        Some(month_day) => (
            format!("{OMITTED_YEAR}-{month_day}"),
            Some(format!("X-APPLE-OMIT-YEAR={OMITTED_YEAR}")),
        ),
        None if v4 && date.len() == 10 => (date.replace('-', ""), None),
        None => (date.to_owned(), None),
    }
}

/// Whether `text` is one of the model's date forms.
fn is_date(text: &str) -> bool {
    let shape: String = text
        .chars()
        .map(|ch| if ch.is_ascii_digit() { 'd' } else { ch })
        .collect();
    matches!(
        shape.as_str(),
        "dddd-dd-dd" | "--dd-dd" | "--dd" | "---dd" | "dddd-dd" | "dddd"
    )
}

/// A `REV` or `CREATED` timestamp: basic (`20261130T101500Z`) or extended form, in UTC or with
/// an offset.
pub(crate) fn read_timestamp(value: &str) -> Option<UtcDateTime> {
    let value = value.trim();
    if let Ok(instant) = UtcDateTime::parse_rfc3339(value) {
        return Some(instant);
    }
    let (date, time) = value.strip_suffix('Z')?.split_once('T')?;
    let number = |text: &str| text.parse::<u8>().ok();
    let digits = |text: &str, count: usize| {
        text.len() == count && text.bytes().all(|byte| byte.is_ascii_digit())
    };
    if !digits(date, 8) || !digits(time, 6) {
        return None;
    }
    UtcDateTime::new(
        date[..4].parse().ok()?,
        number(&date[4..6])?,
        number(&date[6..])?,
        number(&time[..2])?,
        number(&time[2..4])?,
        number(&time[4..])?,
    )
    .ok()
}

/// A timestamp in the basic form both versions take.
pub(crate) fn write_timestamp(instant: UtcDateTime) -> String {
    format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}Z",
        instant.year(),
        instant.month(),
        instant.day(),
        instant.hour(),
        instant.minute(),
        instant.second()
    )
}

#[cfg(test)]
#[path = "date_tests.rs"]
mod tests;
