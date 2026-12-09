//! The pure half of free/busy on Graph: cutting a range under `getSchedule`'s limit, reading a
//! `scheduleInformation`, and naming why Graph gave no answer for an address
//! (`crate::free_busy`).

use core::time::Duration;

use engine_core::{
    calendar::{BusyKind, BusyPeriod, UtcRange},
    scheduling::addresses_match,
    time::{LocalDateTime, UtcDateTime},
};
use engine_provider::{BusyUnknown, CalendarAddress};
use serde_json::Value;

use crate::json::opt_str;

/// The most addresses one `getSchedule` call names: "up to 20 entities at once"
/// (<https://learn.microsoft.com/en-us/graph/outlook-get-free-busy-schedule>, "Limits and error
/// conditions").
pub(crate) const MAX_SCHEDULES: usize = 20;

/// The longest span one call asks for. The same page says the period "must be less than 62
/// days", so 61 days is the longest that is safe.
const LONGEST: Duration = Duration::from_hours(61 * 24);

/// The most pieces one range is cut into. A range this long is not a scheduling question, and
/// every piece costs a call per twenty people.
pub(crate) const MAX_PIECES: usize = 8;

/// An answer that is not busy times: why, and the server's status code for the log.
pub(crate) type Failure = (BusyUnknown, Option<String>);

/// `range` cut into consecutive pieces of at most [`LONGEST`], or `None` where that would take
/// more than [`MAX_PIECES`].
pub(crate) fn pieces(range: &UtcRange) -> Option<Vec<UtcRange>> {
    let mut pieces = Vec::new();
    let mut start = range.start();
    while start < range.end() {
        if pieces.len() == MAX_PIECES {
            return None;
        }
        let end = start
            .checked_add(LONGEST)
            .map_or(range.end(), |end| end.min(range.end()));
        pieces.push(UtcRange::new(start, end).ok()?);
        start = end;
    }
    Some(pieces)
}

/// `at` as the `dateTimeTimeZone` value of a request, in UTC.
pub(crate) fn wall(at: UtcDateTime) -> String {
    let text = at.to_string();
    text.strip_suffix('Z').unwrap_or(&text).to_owned()
}

/// What a `getSchedule` reply says about each of `asked`, in that order: each `scheduleInformation`
/// is matched to an address by its `scheduleId`, never by position, and an address the reply
/// leaves out is `NotAnswered`.
pub(crate) fn read(
    reply: &Value,
    asked: &[CalendarAddress],
) -> Vec<Result<Vec<BusyPeriod>, Failure>> {
    let mut answers: Vec<Result<Vec<BusyPeriod>, Failure>> = asked
        .iter()
        .map(|_| Err((BusyUnknown::NotAnswered, None)))
        .collect();
    let mut taken = vec![false; asked.len()];
    let entries = reply.get("value").and_then(Value::as_array);
    for information in entries.into_iter().flatten() {
        let Some(id) = opt_str(information, "scheduleId") else {
            continue;
        };
        let Some(at) =
            (0..asked.len()).find(|&at| !taken[at] && addresses_match(asked[at].as_str(), id))
        else {
            continue;
        };
        taken[at] = true;
        answers[at] = answer(information);
    }
    answers
}

/// What one `scheduleInformation` says about its address.
pub(crate) fn answer(information: &Value) -> Result<Vec<BusyPeriod>, Failure> {
    if let Some(error) = information.get("error").filter(|error| !error.is_null()) {
        return Err(why(opt_str(error, "responseCode")));
    }
    let items = information
        .get("scheduleItems")
        .and_then(Value::as_array)
        .ok_or((BusyUnknown::NotAnswered, None))?;
    let mut periods = Vec::new();
    for item in items {
        // One item that cannot be read leaves the person unknown: it must not read as free.
        match item_period(item) {
            Item::Busy(period) => periods.push(period),
            Item::NotBusy => {}
            Item::Unreadable => return Err((BusyUnknown::NotAnswered, None)),
        }
    }
    Ok(periods)
}

/// What one `scheduleItem` makes of its time.
enum Item {
    Busy(BusyPeriod),
    /// Not busy time: `free`, or no length.
    NotBusy,
    Unreadable,
}

/// One `scheduleItem` read.
///
/// `tentative`, `oof` and `workingElsewhere` are their kinds; `busy`, `unknown` and any status
/// this adapter does not know are `Busy`, never free. Times are read as UTC, which is what Graph
/// answers in without a `Prefer: outlook.timezone`; an item in another zone cannot be read.
fn item_period(item: &Value) -> Item {
    busy_item(item).unwrap_or(Item::Unreadable)
}

fn busy_item(item: &Value) -> Option<Item> {
    let status = opt_str(item, "status")?.to_ascii_lowercase();
    let kind = match status.as_str() {
        "free" => return Some(Item::NotBusy),
        "tentative" => BusyKind::Tentative,
        "oof" => BusyKind::OutOfOffice,
        "workingelsewhere" => BusyKind::WorkingElsewhere,
        _ => BusyKind::Busy,
    };
    let (start, end) = (instant(item.get("start")?)?, instant(item.get("end")?)?);
    if start == end {
        return Some(Item::NotBusy);
    }
    Some(Item::Busy(BusyPeriod::new(
        UtcRange::new(start, end).ok()?,
        kind,
    )))
}

fn instant(value: &Value) -> Option<UtcDateTime> {
    if !opt_str(value, "timeZone")?.eq_ignore_ascii_case("UTC") {
        return None;
    }
    let local: LocalDateTime = opt_str(value, "dateTime")?.parse().ok()?;
    format!("{local}Z").parse().ok()
}

/// Why Graph gave no busy times, from a `freeBusyError`'s `responseCode`.
///
/// The reference lists no values for the field. `5006` is the one `getSchedule` names, for more
/// than 1000 calendar entries (<https://learn.microsoft.com/en-us/graph/api/calendar-getschedule>).
/// The Exchange response codes (`ErrorMailRecipientNotFound`, `ErrorAccessDenied`, from
/// <https://learn.microsoft.com/en-us/exchange/client-developer/web-service-reference/responsecodetype>)
/// are read too. `5009`, "Unable to resolve e-mail address ... to an Active Directory object", is
/// what a work tenant answered for an address in no directory it can see (observed live,
/// `tests/live_free_busy.rs`). `5016`, "Proxy web request failed", is what it answered for both a
/// missing mailbox in its own domain and an address in another organisation, so it names neither
/// and stays `NotAnswered`. A code not named here is `NotAnswered`. The code is kept for the log
/// when it is token-shaped, and nothing the `message` says is.
pub(crate) fn why(code: Option<&str>) -> Failure {
    let reason = match code {
        Some(
            "ErrorMailRecipientNotFound"
            | "ErrorInvalidSmtpAddress"
            | "ErrorNonExistentMailbox"
            | "5009",
        ) => BusyUnknown::NotFound,
        Some("ErrorAccessDenied") => BusyUnknown::NotPermitted,
        Some("5006") => BusyUnknown::RangeTooLarge,
        _ => BusyUnknown::NotAnswered,
    };
    let status = code
        .filter(|code| {
            code.len() <= 64
                && code
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
        })
        .map(str::to_owned);
    (reason, status)
}

#[cfg(test)]
#[path = "free_busy_wire_tests.rs"]
mod tests;
