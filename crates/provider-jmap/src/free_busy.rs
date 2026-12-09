//! When other people are busy: JMAP's `Principal/getAvailability` (draft-ietf-jmap-calendars), as
//! [`FreeBusy`].
//!
//! - **Reached where the account has the availability capability** (and the principals and
//!   calendars it builds on): [`scope`] is the session's own answer, so `free_busy()` is `None`
//!   without it.
//! - **An address is turned into a principal id first** (`crate::principals`): by `Principal/query`
//!   on `calendarAddress`, else, where the server refuses that (STALWART-NEW-1), by reading the
//!   principals the account can see. An address no principal has is `NotFound`; a principal the
//!   account may not ask about is `NotPermitted`.
//! - **One call per person and piece, with explicit ids.** A server does not resolve a
//!   back-reference into `getAvailability`'s `id` (STALWART-NEW-2), so the calls carry the ids and
//!   are packed into as few requests as `maxCallsInRequest` allows. An error answers its own call
//!   and stops no other.
//! - **A range longer than `maxAvailabilityDuration` is asked in consecutive pieces**
//!   ([`pieces`](crate::free_busy_wire::pieces)) and the answers stitched. A person is answered
//!   only when every piece was; one that failed makes that person unknown, with its error's reason.
//! - **The window is the range asked.** A call that succeeds answers for exactly the span asked
//!   (draft-ietf-jmap-calendars, `Principal/getAvailability`, states no narrower reading), so there
//!   is no other window to report.
//! - **A status this adapter does not know is `Busy`**, never free; a period that cannot be read
//!   leaves the person unknown. The server's status kept for the log is the method error's `type`
//!   and nothing it wrote in prose.

use async_trait::async_trait;
use engine_core::{
    calendar::{BusyPeriod, UtcRange},
    ids::AccountId,
};
use engine_provider::{
    BusyUnknown, CalendarAddress, FreeBusy, FreeBusyQuery, FreeBusyReport, FreeBusyReportBuilder,
    ProviderError, ProviderResult,
};
use serde_json::{Value, json};

use crate::{
    JmapProvider,
    error::JmapError,
    executor::Executor,
    free_busy_wire::{periods, pieces, why},
    principals::{self, Named},
    request::{Request, ResultRef, capability},
    session::Session,
    session_accounts::JmapAccountId,
};

/// The capabilities every call here declares: the availability method, the principals it names and
/// the calendars facet that carries a principal's address.
const USING: [&str; 4] = [
    capability::CORE,
    capability::PRINCIPALS,
    capability::PRINCIPALS_AVAILABILITY,
    capability::CALENDARS,
];

/// The account the availability calls address, where the session gives this client one with
/// everything they build on ([`Session::extension_account`], the one lookup).
pub(crate) fn scope(session: &Session) -> Option<&JmapAccountId> {
    session.extension_account(capability::PRINCIPALS)?;
    session.extension_account(capability::CALENDARS)?;
    session.extension_account(capability::PRINCIPALS_AVAILABILITY)
}

/// Whether the account has free/busy.
pub(crate) fn reachable(session: &Session) -> bool {
    scope(session).is_some()
}

/// What became of an address on its way to a principal.
enum Resolved {
    /// The principal's id.
    Target(String),
    /// No answer can be asked for.
    Unknown(BusyUnknown, Option<String>),
}

/// An answer that is not busy times.
type Failure = (BusyUnknown, Option<String>);

#[async_trait]
impl FreeBusy for JmapProvider {
    async fn busy_times(
        &self,
        _account: &AccountId,
        query: &FreeBusyQuery,
    ) -> ProviderResult<FreeBusyReport> {
        let executor = self.executor();
        let session = executor.session();
        let account = scope(session)
            .ok_or_else(|| ProviderError::invalid_state("this account has no free/busy to ask"))?;
        let mut report = FreeBusyReport::builder(query);
        let Some(pieces) = pieces(query.range(), session.max_availability_duration()) else {
            for address in query.addresses() {
                unknown(&mut report, address, (BusyUnknown::RangeTooLarge, None));
            }
            return Ok(report.finish());
        };

        let resolved = resolve(executor, account, query.addresses()).await?;
        let mut asks = Vec::new();
        for (address, resolved) in query.addresses().iter().zip(resolved) {
            match resolved {
                Resolved::Target(id) => asks.push((address, id)),
                Resolved::Unknown(reason, status) => {
                    unknown(&mut report, address, (reason, status));
                }
            }
        }

        let answers = ask(executor, account, &asks, &pieces).await?;
        for ((address, _), answer) in asks.iter().zip(answers) {
            match answer {
                Ok(periods) => {
                    let recorded = report.answered(address, *query.range(), periods);
                    debug_assert!(recorded, "an address that was not asked");
                }
                Err(failure) => unknown(&mut report, address, failure),
            }
        }
        Ok(report.finish())
    }
}

fn unknown(report: &mut FreeBusyReportBuilder, address: &CalendarAddress, failure: Failure) {
    let recorded = report.unknown(address, failure.0, failure.1);
    debug_assert!(recorded, "an address that was not asked");
}

/// The busy times of each of `asks` (an address and its principal id) over every piece of the
/// range: one call per person and piece, packed into requests of at most `maxCallsInRequest`.
async fn ask(
    executor: &dyn Executor,
    account: &JmapAccountId,
    asks: &[(&CalendarAddress, String)],
    pieces: &[UtcRange],
) -> Result<Vec<Result<Vec<BusyPeriod>, Failure>>, JmapError> {
    let jobs: Vec<(usize, &UtcRange)> = (0..asks.len())
        .flat_map(|person| pieces.iter().map(move |piece| (person, piece)))
        .collect();
    let mut answers: Vec<Result<Vec<BusyPeriod>, Failure>> =
        asks.iter().map(|_| Ok(Vec::new())).collect();
    for batch in jobs.chunks(executor.session().limits().max_calls_in_request.max(1)) {
        let mut request = Request::new(USING);
        let calls: Vec<_> = batch
            .iter()
            .map(|&(person, piece)| {
                request.invoke(
                    "Principal/getAvailability",
                    json!({
                        "accountId": account,
                        "id": asks[person].1,
                        "utcStart": piece.start().to_string(),
                        "utcEnd": piece.end().to_string(),
                        "showDetails": false,
                    }),
                )
            })
            .collect();
        let response = executor.execute(&request).await?;
        for (&(person, piece), call) in batch.iter().zip(&calls) {
            let piece = match response.result_named(call, "Principal/getAvailability") {
                Ok(result) => periods(result, piece).ok_or((BusyUnknown::NotAnswered, None)),
                Err(error) => Err(why(&error)),
            };
            // The first piece that failed is the reason; one that answered adds its periods.
            match (&mut answers[person], piece) {
                (Ok(all), Ok(more)) => all.extend(more),
                (answer @ Ok(_), Err(failure)) => *answer = Err(failure),
                (Err(_), _) => {}
            }
        }
    }
    Ok(answers)
}

/// Each address's principal, in asking order.
async fn resolve(
    executor: &dyn Executor,
    account: &JmapAccountId,
    addresses: &[CalendarAddress],
) -> Result<Vec<Resolved>, JmapError> {
    let mut resolved = by_query(executor, account, addresses).await?;
    if resolved.iter().all(Option::is_some) {
        return Ok(resolved.into_iter().flatten().collect());
    }
    let directory = match principals::directory(executor, account).await {
        Ok(directory) => Ok(directory),
        // A server that lists nobody to this account says why for everyone it was asked about.
        Err(error @ (JmapError::Method { .. } | JmapError::Protocol(_))) => Err(why(&error)),
        Err(error) => return Err(error),
    };
    Ok(addresses
        .iter()
        .zip(resolved.drain(..))
        .map(|(address, done)| {
            done.unwrap_or_else(|| match &directory {
                Ok(directory) => target(principals::named(directory, address.as_str())),
                Err((reason, status)) => Resolved::Unknown(*reason, status.clone()),
            })
        })
        .collect())
}

/// `named` as something to ask about: refused where the account may not, and where the address
/// is more than one principal's.
fn target(named: Named<'_>) -> Resolved {
    match named {
        Named::No => Resolved::Unknown(BusyUnknown::NotFound, None),
        Named::Several => Resolved::Unknown(BusyUnknown::NotAnswered, None),
        Named::One(principal)
            if principal
                .calendar
                .as_ref()
                .is_some_and(|c| !c.may_get_availability) =>
        {
            Resolved::Unknown(BusyUnknown::NotPermitted, None)
        }
        Named::One(principal) => Resolved::Target(principal.id.clone()),
    }
}

/// Each address turned into a principal by `Principal/query` on `calendarAddress`; `None` for
/// one not tried, because the server refused the method or the filter (STALWART-NEW-1) and the
/// rest are left to the directory.
///
/// The query's ids are read back with `Principal/get` and the address matched again exactly: a
/// server may take the filter as "contains", and an address that only contains another is
/// someone else.
async fn by_query(
    executor: &dyn Executor,
    account: &JmapAccountId,
    addresses: &[CalendarAddress],
) -> Result<Vec<Option<Resolved>>, JmapError> {
    let mut resolved: Vec<Option<Resolved>> = addresses.iter().map(|_| None).collect();
    let per_request = (executor.session().limits().max_calls_in_request / 2).max(1);
    for (batch, slots) in addresses
        .chunks(per_request)
        .zip(resolved.chunks_mut(per_request))
    {
        let mut request = Request::new(USING);
        let calls: Vec<_> = batch
            .iter()
            .map(|address| {
                let query = request.invoke(
                    "Principal/query",
                    json!({
                        "accountId": account,
                        "filter": { "calendarAddress": address.as_str() },
                    }),
                );
                let mut get = serde_json::Map::new();
                get.insert("accountId".to_owned(), json!(account));
                get.insert(
                    "properties".to_owned(),
                    json!(["id", "type", "name", "capabilities"]),
                );
                ResultRef::new(&query, "Principal/query", "/ids").set_on(&mut get, "ids");
                let get = request.invoke("Principal/get", Value::Object(get));
                (query, get)
            })
            .collect();
        let response = executor.execute(&request).await?;
        let mut refused = false;
        for ((address, slot), (query, get)) in batch.iter().zip(slots.iter_mut()).zip(&calls) {
            let outcome = response
                .result_named(query, "Principal/query")
                .and_then(|_| response.result_named(get, "Principal/get"))
                .and_then(|result| {
                    principals::parse(result)
                        .ok_or_else(|| JmapError::protocol("Principal/get answered no list"))
                });
            *slot = match outcome {
                Ok(found) => Some(target(principals::named(&found, address.as_str()))),
                Err(JmapError::Method { error_type, .. })
                    if matches!(
                        error_type.as_str(),
                        "forbidden" | "unsupportedFilter" | "unknownMethod"
                    ) =>
                {
                    refused = true;
                    None
                }
                Err(error) => {
                    let (reason, status) = why(&error);
                    Some(Resolved::Unknown(reason, status))
                }
            };
        }
        if refused {
            // Only what was refused is left to the directory: an answer or another error stands.
            break;
        }
    }
    Ok(resolved)
}

#[cfg(test)]
#[path = "free_busy_lookup_tests.rs"]
mod lookup_tests;
#[cfg(test)]
#[path = "free_busy_split_tests.rs"]
mod split_tests;
#[cfg(test)]
#[path = "free_busy_tests.rs"]
mod tests;
