//! Asking when other people are busy, through the principal's scheduling outbox (RFC 6638 §5).
//!
//! A `VFREEBUSY` request is `POST`ed to the outbox and answered with a `schedule-response`, one
//! `response` per attendee ([`schedule_response`](crate::schedule_response)). The organiser is
//! the first `mailto:` address of the principal's `calendar-user-address-set`: a server accepts
//! only an address of the outbox's owner. An account with none cannot ask, which is
//! [`ProviderError::invalid_state`], as is a server that refuses the whole `POST` with `403`
//! (Nextcloud's `disableFreeBusy`, or another user's outbox).
//!
//! The range asked is always whole UTC days covering the query's, and the answer is clipped back
//! to the query's (NEXTCLOUD-NEW-1: Nextcloud answers a window that does not start at UTC
//! midnight wrongly busy when the user has working hours). It costs nothing on a server that
//! answers any window.

use async_trait::async_trait;
use engine_core::{
    calendar::{BusyPeriod, UtcRange},
    dav_href::{DavHref, HrefContext},
    ids::AccountId,
    time::UtcDateTime,
};
use engine_ical::{build_free_busy_request, parse_free_busy_reply};
use engine_provider::{
    BusyUnknown, CalendarAddress, CalendarWrites, FreeBusy, FreeBusyQuery, FreeBusyReport,
    ProviderError, ProviderResult, SchedulingIdentity,
};
use tokio::sync::OnceCell;

use crate::{
    discovery::{self, CalendarHome},
    error::CalDavError,
    provider::CalDavProvider,
    schedule_response::{ScheduleReply, parse_schedule_response},
    transport::{DavMethod, Precondition, WriteRequest, WriteTarget},
};

/// What a request body is sent as: a scheduling `REQUEST` (RFC 6638 §5, RFC 5546 §3.3).
const REQUEST_TYPE: &str = "text/calendar; method=REQUEST; charset=utf-8";

/// Where this account's scheduling outbox is, and what has been learned about the rooms.
#[derive(Debug, Default)]
pub(crate) struct SchedulingAccess {
    /// The outbox, once known: set at connect when discovery read the principal, else read from
    /// the principal on first use. `Some(None)` is a principal that has none.
    outbox: OnceCell<Option<DavHref>>,
    /// Whether the principal was not read at connect and can be asked for its outbox.
    readable: bool,
    /// The collections that accept a search on `calendar-user-type` (`rooms.rs`).
    pub(crate) room_collections: OnceCell<Vec<String>>,
}

impl SchedulingAccess {
    /// What discovery learned of `home`'s principal, with its outbox read as an id.
    pub(crate) fn new(home: &CalendarHome, cx: &HrefContext) -> Self {
        let outbox = home
            .schedule_outbox
            .as_deref()
            .and_then(|url| DavHref::collection(url, cx).ok());
        let known = outbox.is_some() || home.scheduling_collections.is_some();
        Self {
            outbox: if known {
                OnceCell::new_with(Some(outbox))
            } else {
                OnceCell::new()
            },
            readable: !known && home.principal.is_some(),
            room_collections: OnceCell::new(),
        }
    }

    /// Whether a question can be posted: an outbox is known, or can be read from the principal.
    fn may_ask(&self) -> bool {
        self.outbox.get().map_or(self.readable, Option::is_some)
    }
}

impl CalDavProvider {
    /// Whether this account can ask about free/busy and list rooms: the server schedules for
    /// itself (`calendar-auto-schedule`) and the principal has an outbox. A plain CalDAV server
    /// (SabreDAV without its scheduling plugin) has neither.
    pub(crate) fn can_ask_free_busy(&self) -> bool {
        self.capabilities.calendar_scheduling() && self.scheduling.may_ask()
    }

    /// The outbox, read from the principal when connect did not.
    async fn outbox(&self) -> ProviderResult<&DavHref> {
        let found =
            self.scheduling
                .outbox
                .get_or_try_init(|| async {
                    let Some(principal) = &self.principal else {
                        return Ok(None);
                    };
                    let url = discovery::principal_outbox(self.executor(), principal).await?;
                    Ok::<_, CalDavError>(url.and_then(|url| {
                        DavHref::collection(&url, &self.executor.href_context()).ok()
                    }))
                })
                .await?;
        found.as_ref().ok_or_else(|| {
            ProviderError::invalid_state("the server names no scheduling outbox for this account")
        })
    }

    /// The address the question is asked as: the first `mailto:` address the server schedules
    /// this user as.
    async fn organiser(&self, account: &AccountId) -> ProviderResult<SchedulingIdentity> {
        let addresses = self.calendar_user_addresses(account).await?;
        addresses
            .addresses()
            .iter()
            .find_map(|address| CalendarAddress::parse(address).ok())
            .map(SchedulingIdentity::new)
            .ok_or_else(|| {
                ProviderError::invalid_state(
                    "the server names no calendar address for this account, so it cannot be asked who is busy",
                )
            })
    }
}

#[async_trait]
impl FreeBusy for CalDavProvider {
    async fn busy_times(
        &self,
        account: &AccountId,
        query: &FreeBusyQuery,
    ) -> ProviderResult<FreeBusyReport> {
        let outbox = self.outbox().await?;
        let organiser = self.organiser(account).await?;
        let asked = whole_days(query.range())?;
        let request = FreeBusyQuery::new(asked, query.addresses().iter().cloned())
            .map_err(|err| ProviderError::invalid_state(err.to_string()))?;
        let body = build_free_busy_request(
            &organiser,
            &request,
            &format!("freebusy-{}", crate::calendar_create::fresh_segment()),
            now()?,
        )
        .map_err(CalDavError::from)?;
        let response = self
            .executor()
            .send_write(WriteRequest {
                method: DavMethod::Post,
                href: WriteTarget::Href(outbox.clone()),
                content_type: Some(REQUEST_TYPE),
                precondition: Precondition::None,
                body: body.as_str().to_owned(),
            })
            .await?;
        match response.status {
            200..=299 => {}
            403 if response.retry_after.is_none() => {
                return Err(ProviderError::invalid_state(
                    "the server does not answer free/busy questions for this account",
                ));
            }
            status => {
                return Err(CalDavError::status(status, response.body)
                    .with_retry_after(response.retry_after)
                    .into());
            }
        }
        Ok(report(query, &parse_schedule_response(&response.body)?))
    }
}

/// `range` widened to whole UTC days.
fn whole_days(range: &UtcRange) -> ProviderResult<UtcRange> {
    let midnight =
        |at: UtcDateTime| UtcDateTime::new(at.year(), at.month(), at.day(), 0, 0, 0).ok();
    let widened = (|| {
        let start = midnight(range.start())?;
        let floor = midnight(range.end())?;
        let end = if floor == range.end() {
            floor
        } else {
            floor.checked_add(core::time::Duration::from_hours(24))?
        };
        UtcRange::new(start, end).ok()
    })();
    widened.ok_or_else(|| {
        ProviderError::invalid_state("the range is outside what a server can be asked")
    })
}

/// The clock, for a request's `DTSTAMP`.
fn now() -> ProviderResult<UtcDateTime> {
    let now = time::OffsetDateTime::now_utc();
    UtcDateTime::new(
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second(),
    )
    .map_err(|_| ProviderError::invalid_state("the clock is outside the range a request can state"))
}

/// What one response says about its recipient.
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Answered(UtcRange, Vec<BusyPeriod>),
    Unknown(BusyUnknown, Option<String>),
}

/// What `replies` say about each address `query` asked: the server's answer clipped back to the
/// range asked, `NotFound` for `3.7` and `NotPermitted` for `3.8` (RFC 5546 §3.6), and
/// `NotAnswered` for anything else, an unreadable calendar included. An address with no reply
/// stays `NotAnswered` when the report is finished, and so does one the server answered twice
/// with different outcomes: neither is taken over the other.
fn report(query: &FreeBusyQuery, replies: &[ScheduleReply]) -> FreeBusyReport {
    let mut outcomes: Vec<(CalendarAddress, Outcome)> = Vec::new();
    for reply in replies {
        let Ok(address) = CalendarAddress::parse(
            reply
                .recipient
                .get(..7)
                .filter(|scheme| scheme.eq_ignore_ascii_case("mailto:"))
                .map_or(reply.recipient.as_str(), |_| &reply.recipient[7..]),
        ) else {
            continue;
        };
        let status = reply.code().map(str::to_owned);
        let outcome = match reply.code() {
            Some(code) if code.starts_with("2.") => match answer(query, &address, reply) {
                Some((window, periods)) => Outcome::Answered(window, periods),
                None => Outcome::Unknown(BusyUnknown::NotAnswered, status),
            },
            Some("3.7") => Outcome::Unknown(BusyUnknown::NotFound, status),
            Some("3.8") => Outcome::Unknown(BusyUnknown::NotPermitted, status),
            _ => Outcome::Unknown(BusyUnknown::NotAnswered, status),
        };
        match outcomes
            .iter_mut()
            .find(|(known, _)| known.as_str().eq_ignore_ascii_case(address.as_str()))
        {
            Some((_, known)) if *known != outcome => {
                *known = Outcome::Unknown(BusyUnknown::NotAnswered, None);
            }
            Some(_) => {}
            None => outcomes.push((address, outcome)),
        }
    }
    let mut report = FreeBusyReport::builder(query);
    for (address, outcome) in outcomes {
        let _ = match outcome {
            Outcome::Answered(window, periods) => report.answered(&address, window, periods),
            Outcome::Unknown(reason, status) => report.unknown(&address, reason, status),
        };
    }
    report.finish()
}

/// The window and busy periods of the reply `reply` carries for `address`, clipped to the
/// query's range; `None` when there is no calendar, it does not read, or it covers none of the
/// range.
///
/// A `VFREEBUSY` naming the recipient is the answer. One that names nobody is taken only when
/// it is the only one, since with several there is no telling whose it is.
fn answer(
    query: &FreeBusyQuery,
    address: &CalendarAddress,
    reply: &ScheduleReply,
) -> Option<(UtcRange, Vec<BusyPeriod>)> {
    let mut parts = parse_free_busy_reply(reply.calendar_data.as_deref()?).ok()?;
    let named = parts.iter().position(|part| {
        part.attendee
            .as_ref()
            .is_some_and(|who| who.as_str().eq_ignore_ascii_case(address.as_str()))
    });
    let own = match named {
        Some(index) => parts.swap_remove(index),
        None if parts.len() == 1 && parts[0].attendee.is_none() => parts.remove(0),
        None => return None,
    };
    let window = own.window.intersection(query.range())?;
    Some((window, own.periods))
}

#[cfg(test)]
#[path = "free_busy_tests.rs"]
mod tests;
