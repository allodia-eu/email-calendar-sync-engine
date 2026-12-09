//! When other people are busy: `POST /calendar/v3/freeBusy`
//! (<https://developers.google.com/workspace/calendar/api/v3/reference/freebusy/query>), as
//! [`FreeBusy`] on the calendar provider.
//!
//! - **Fifty calendars a call.** `calendarExpansionMax` is documented with a maximum of 50, so
//!   addresses are batched at 50 and `calendarExpansionMax` is not sent.
//! - **No splitting of the range.** The reference documents no longest range. Google refuses a long
//!   one with `400 timeRangeTooLong` (observed: a little under four months is answered, and four
//!   months is not), which is read as `RangeTooLarge` for everyone, never as an error.
//! - **Matched by id, case-insensitively**, never by position; an address Google left out of
//!   `calendars` is unknown ([`FreeBusyReport`]). An entry with `errors` is read as an error even
//!   though Google sends `busy: []` beside it (observed): an empty list there is no answer.
//! - **Every busy period is `Busy`**: Google grades nothing.
//! - **The window** is what the reply says it queried (`timeMin` and `timeMax`, "the interval that
//!   was queried") inside the range asked, and the range asked where the reply does not say or says
//!   unreadably. An entry without errors answers that whole interval. A stated interval that is
//!   inverted or shares nothing with the range asked answers nobody.
//! - **A group is not answered.** Groups are not asked for. An address that is a group, which
//!   Google answers under `groups` and by expanding its members into `calendars`, has no entry of
//!   its own in `calendars`, so it is unknown and its members are ignored.
//! - **Only the reason is kept** as the status for the log (`notFound`), never a message.

use async_trait::async_trait;
use engine_core::{
    calendar::{BusyKind, BusyPeriod, UtcRange},
    ids::AccountId,
    scheduling::addresses_match,
    time::UtcDateTime,
};
use engine_provider::{
    BusyUnknown, CalendarAddress, FreeBusy, FreeBusyQuery, FreeBusyReport, ProviderResult,
};
use serde_json::{Value, json};

use crate::{calendar::GoogleCalendarProvider, error::GoogleError, json::opt_str};

/// The most calendars one call names (`calendarExpansionMax`, "Maximum 50").
const MAX_CALENDARS: usize = 50;

/// An answer that is not busy times: why, and the reason for the log.
type Failure = (BusyUnknown, Option<String>);

#[async_trait]
impl FreeBusy for GoogleCalendarProvider {
    async fn busy_times(
        &self,
        _account: &AccountId,
        query: &FreeBusyQuery,
    ) -> ProviderResult<FreeBusyReport> {
        let mut report = FreeBusyReport::builder(query);
        for batch in query.addresses().chunks(MAX_CALENDARS) {
            let answers = match self.ask(batch, query.range()).await {
                Ok(reply) => read(&reply, batch, query.range()),
                Err(GoogleError::Status {
                    status: 400,
                    reason: Some(reason),
                    ..
                }) if reason == "timeRangeTooLong" => batch
                    .iter()
                    .map(|_| Err((BusyUnknown::RangeTooLarge, Some(reason.clone()))))
                    .collect(),
                Err(error) => return Err(error.into()),
            };
            for (address, answer) in batch.iter().zip(answers) {
                let recorded = match answer {
                    Ok((window, periods)) => report.answered(address, window, periods),
                    Err((reason, status)) => report.unknown(address, reason, status),
                };
                debug_assert!(recorded, "an address that was not asked");
            }
        }
        Ok(report.finish())
    }
}

impl GoogleCalendarProvider {
    async fn ask(&self, batch: &[CalendarAddress], range: &UtcRange) -> Result<Value, GoogleError> {
        let client = self.client();
        let body = json!({
            "timeMin": range.start().to_string(),
            "timeMax": range.end().to_string(),
            "items": batch.iter().map(|address| json!({ "id": address.as_str() })).collect::<Vec<_>>(),
        });
        client
            .post(
                &client.url("/calendar/v3/freeBusy"),
                "application/json",
                serde_json::to_vec(&body)?,
            )
            .await?
            .ok_or_else(|| GoogleError::protocol("freeBusy answered with no body"))
    }
}

type Answer = Result<(UtcRange, Vec<BusyPeriod>), Failure>;

/// What a `freeBusy` reply says about each of `asked`, in that order.
fn read(reply: &Value, asked: &[CalendarAddress], range: &UtcRange) -> Vec<Answer> {
    let window = window(reply, range);
    let calendars = reply.get("calendars").and_then(Value::as_object);
    asked
        .iter()
        .map(|address| {
            let entry = calendars
                .into_iter()
                .flatten()
                .find(|(id, _)| addresses_match(id, address.as_str()))
                .map(|(_, entry)| entry)
                .ok_or((BusyUnknown::NotAnswered, None))?;
            let window = window.ok_or((BusyUnknown::NotAnswered, None))?;
            answer(entry).map(|periods| (window, periods))
        })
        .collect()
}

/// The interval Google says it answered, inside `range`. Where the reply states none, or not in a
/// form that reads, it is `range`. A stated interval that is inverted or shares no instant with
/// `range` is `None`: the server vouches for nothing that was asked.
fn window(reply: &Value, range: &UtcRange) -> Option<UtcRange> {
    let instant =
        |key: &str| opt_str(reply, key).and_then(|text| UtcDateTime::parse_rfc3339(text).ok());
    match instant("timeMin").zip(instant("timeMax")) {
        None => Some(*range),
        Some((start, end)) => UtcRange::new(start, end).ok()?.intersection(range),
    }
}

/// One `calendars.<id>` entry: errors first, then its busy periods.
fn answer(entry: &Value) -> Result<Vec<BusyPeriod>, Failure> {
    if let Some(errors) = entry
        .get("errors")
        .and_then(Value::as_array)
        .filter(|errors| !errors.is_empty())
    {
        return Err(why(opt_str(&errors[0], "reason")));
    }
    let busy = entry
        .get("busy")
        .and_then(Value::as_array)
        .ok_or((BusyUnknown::NotAnswered, None))?;
    let mut periods = Vec::new();
    for period in busy {
        let instant =
            |key: &str| opt_str(period, key).and_then(|text| UtcDateTime::parse_rfc3339(text).ok());
        let (start, end) = instant("start")
            .zip(instant("end"))
            .ok_or((BusyUnknown::NotAnswered, None))?;
        if start == end {
            continue;
        }
        let span = UtcRange::new(start, end).map_err(|_| (BusyUnknown::NotAnswered, None))?;
        periods.push(BusyPeriod::new(span, BusyKind::Busy));
    }
    Ok(periods)
}

/// Why Google gave no busy times, from an error's `reason`. `notFound` is the one it uses for a
/// calendar that does not exist or is not accessible to the caller (observed for an address no
/// Google account has, and for one in another provider), so it is `NotFound`: Google does not
/// say a refusal from an absence. `groupTooBig`, `tooManyCalendarsRequested` and `internalError`
/// are listed in the reference and are `NotAnswered`, as is any reason not listed. The reason is
/// kept for the log when it is token-shaped.
fn why(reason: Option<&str>) -> Failure {
    let unknown = match reason {
        Some("notFound") => BusyUnknown::NotFound,
        _ => BusyUnknown::NotAnswered,
    };
    let status = reason
        .filter(|reason| {
            reason.len() <= 64 && reason.bytes().all(|byte| byte.is_ascii_alphanumeric())
        })
        .map(str::to_owned);
    (unknown, status)
}

#[cfg(test)]
#[path = "free_busy_tests.rs"]
mod tests;
