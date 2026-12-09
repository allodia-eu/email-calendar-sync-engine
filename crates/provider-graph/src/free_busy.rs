//! When other people are busy: `POST {root}/calendar/getSchedule`
//! (<https://learn.microsoft.com/en-us/graph/api/calendar-getschedule>), as [`FreeBusy`].
//!
//! - **Work and school accounts only.** Graph supports no personal Microsoft account here, so the
//!   provider learns the account's affiliation once
//!   ([`GraphClient::affiliation`](crate::GraphClient::affiliation), cached) and a personal
//!   account's call fails with [`invalid_state`](ProviderError::invalid_state). `free_busy()` is
//!   `Some` for every Graph provider: the answer is known only by asking.
//! - **Asked at the provider's root**, so a provider bound to a shared mailbox asks as
//!   `/users/{address}/calendar/getSchedule`, as its calendar reads do.
//! - **In UTC**: the request names `startTime` and `endTime` as UTC and sends `Prefer:
//!   outlook.timezone="UTC"`, so every `scheduleItem` comes back in UTC.
//! - **Twenty addresses a call, 61 days a piece** ([`crate::free_busy_wire`]): addresses are
//!   batched and a longer range is asked in consecutive pieces and stitched. An address is answered
//!   only when every piece was; the first that was not decides why it is unknown.
//! - **Matched by `scheduleId`, never by position**, case-insensitively. An address Graph left out
//!   of its answer is unknown ([`FreeBusyReport`]).
//! - **The window is the range asked.** A `scheduleInformation` without an `error` covers the whole
//!   `startTime` to `endTime` (the reference states no narrower reading), so there is no other
//!   window to report.
//! - **Working hours are not read**: the neutral model leaves them out.

use async_trait::async_trait;
use engine_core::{
    affiliation::Affiliation,
    calendar::{BusyPeriod, UtcRange},
    ids::AccountId,
};
use engine_provider::{
    BusyUnknown, CalendarAddress, FreeBusy, FreeBusyQuery, FreeBusyReport, ProviderError,
    ProviderResult,
};
use serde_json::{Value, json};

use crate::{
    error::GraphError,
    free_busy_wire::{Failure, MAX_SCHEDULES, pieces, read, wall},
    provider::GraphProvider,
};

/// The `Prefer` value that has Graph answer in UTC.
const PREFER: &str = "outlook.timezone=\"UTC\"";

impl GraphProvider {
    /// Refuses a personal Microsoft account, which `getSchedule` and `findRooms` do not serve.
    pub(crate) async fn require_work_account(&self, what: &str) -> ProviderResult<()> {
        let affiliation = self
            .affiliation
            .get_or_try_init(|| self.client().affiliation())
            .await?;
        match affiliation {
            Affiliation::Personal => Err(ProviderError::invalid_state(format!(
                "Microsoft Graph does not offer {what} for a personal Microsoft account"
            ))),
            Affiliation::Organization(_) => Ok(()),
        }
    }
}

#[async_trait]
impl FreeBusy for GraphProvider {
    async fn busy_times(
        &self,
        _account: &AccountId,
        query: &FreeBusyQuery,
    ) -> ProviderResult<FreeBusyReport> {
        self.require_work_account("free/busy").await?;
        let mut report = FreeBusyReport::builder(query);
        let Some(pieces) = pieces(query.range()) else {
            for address in query.addresses() {
                let recorded = report.unknown(address, BusyUnknown::RangeTooLarge, None);
                debug_assert!(recorded, "an address that was not asked");
            }
            return Ok(report.finish());
        };
        let mut answers: Vec<Result<Vec<BusyPeriod>, Failure>> =
            query.addresses().iter().map(|_| Ok(Vec::new())).collect();
        for (batch, answered) in query
            .addresses()
            .chunks(MAX_SCHEDULES)
            .zip(answers.chunks_mut(MAX_SCHEDULES))
        {
            for piece in &pieces {
                let reply = self.get_schedule(batch, piece).await?;
                for (slot, piece_answer) in answered.iter_mut().zip(read(&reply, batch)) {
                    // The first piece that failed is the reason; one that answered adds periods.
                    match (&mut *slot, piece_answer) {
                        (Ok(all), Ok(more)) => all.extend(more),
                        (slot @ Ok(_), Err(failure)) => *slot = Err(failure),
                        (Err(_), _) => {}
                    }
                }
            }
        }
        for (address, answer) in query.addresses().iter().zip(answers) {
            let recorded = match answer {
                Ok(periods) => report.answered(address, *query.range(), periods),
                Err((reason, status)) => report.unknown(address, reason, status),
            };
            debug_assert!(recorded, "an address that was not asked");
        }
        Ok(report.finish())
    }
}

impl GraphProvider {
    async fn get_schedule(
        &self,
        batch: &[CalendarAddress],
        piece: &UtcRange,
    ) -> Result<Value, GraphError> {
        let client = self.client();
        let body = json!({
            "schedules": batch.iter().map(CalendarAddress::as_str).collect::<Vec<_>>(),
            "startTime": { "dateTime": wall(piece.start()), "timeZone": "UTC" },
            "endTime": { "dateTime": wall(piece.end()), "timeZone": "UTC" },
        });
        client
            .post_with_prefer(
                &client.url("/calendar/getSchedule"),
                "application/json",
                PREFER,
                serde_json::to_vec(&body)?,
            )
            .await?
            .ok_or_else(|| GraphError::protocol("getSchedule answered with no body"))
    }
}

#[cfg(test)]
#[path = "free_busy_tests.rs"]
mod tests;
