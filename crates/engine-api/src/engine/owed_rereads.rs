//! Event scopes a calendar write could not re-read because another pass held them.
//!
//! A write returns a receipt, and the store learns the server's copy from a delta read made
//! after it. A pass that holds the event scope when the write lands may have begun its own
//! read earlier: it commits a cursor from before the write and settles without it, and
//! nothing would read again. So a write that finds the scope held records the scope here, and
//! every pass this engine runs over event scopes ends by reading what is owed.
//!
//! The record lives in the engine, not the store: a pass of another process on the same store
//! never settles it, and a restart forgets it. Both leave the store stale until the next
//! sync, the one thing that always reads past a cursor.

use core::time::Duration;
use std::sync::Mutex;

use engine_core::ids::{AccountId, CalendarId};
use engine_provider::Provider;
use engine_sync::{EventSyncReport, reconcile_calendar_events};

use super::{LEASE_TTL, map_sync_error, worker};
use crate::{ApiError, Engine};

/// The pauses between a write's attempts to claim a held scope before it records the debt.
///
/// Long enough for a pass that reads nothing from the server (re-expanding a window), which
/// no later pass of this engine would follow with a read; short against a sync, which does.
const GRACE: [Duration; 5] = [
    Duration::from_millis(25),
    Duration::from_millis(50),
    Duration::from_millis(100),
    Duration::from_millis(200),
    Duration::from_millis(400),
];

/// The `(account, calendar)` pairs whose event scope owes a re-read.
#[derive(Debug, Default)]
pub(super) struct OwedRereads(Mutex<Vec<(AccountId, CalendarId)>>);

impl OwedRereads {
    fn owe(&self, account: &AccountId, calendar: &CalendarId) {
        let mut owed = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !owed.iter().any(|(a, c)| a == account && c == calendar) {
            owed.push((account.clone(), calendar.clone()));
        }
    }

    fn forgive(&self, account: &AccountId, calendar: &CalendarId) {
        let mut owed = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        owed.retain(|(a, c)| a != account || c != calendar);
    }

    fn take(&self, account: &AccountId) -> Vec<CalendarId> {
        let mut owed = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (mine, rest) = core::mem::take(&mut *owed)
            .into_iter()
            .partition::<Vec<_>, _>(|(a, _)| a == account);
        *owed = rest;
        mine.into_iter().map(|(_, calendar)| calendar).collect()
    }
}

impl Engine {
    /// Re-reads one calendar's events after a write the server has accepted.
    ///
    /// A scope another pass holds is tried again for a short while; if it is still held, the
    /// debt is recorded and the caller gets [`ApiError::Busy`]: the pass holding it, or the
    /// next pass of this engine over event scopes, reads it once it is free.
    pub(super) async fn reconcile_written_calendar<P: Provider>(
        &self,
        provider: &P,
        account: &AccountId,
        calendar: &CalendarId,
    ) -> Result<EventSyncReport, ApiError> {
        let mut pauses = GRACE.iter();
        let mut owed = false;
        loop {
            let err = match reconcile_calendar_events(
                provider,
                &self.store,
                account,
                calendar,
                worker(),
                LEASE_TTL,
            )
            .await
            {
                Ok(report) => {
                    if owed {
                        self.owed.forgive(account, calendar);
                    }
                    return Ok(report);
                }
                Err(err) => err,
            };
            if !err.is_busy() {
                if owed {
                    self.owed.forgive(account, calendar);
                }
                return Err(map_sync_error(err));
            }
            // Recorded before the first retry, so a pass that ends between two attempts finds it.
            self.owed.owe(account, calendar);
            owed = true;
            let Some(pause) = pauses.next() else {
                return Err(ApiError::Busy);
            };
            tokio::time::sleep(*pause).await;
        }
    }

    /// Reads every event scope of `account` that a write found held, once each.
    ///
    /// Run by a pass over event scopes after it has released its own. A scope still held is
    /// left owed for the pass that holds it; a read that fails is dropped, as the next sync
    /// reads past the cursor anyway.
    pub(super) async fn settle_owed_rereads<P: Provider>(&self, provider: &P, account: &AccountId) {
        loop {
            let owed = self.owed.take(account);
            if owed.is_empty() {
                return;
            }
            let mut held = false;
            for calendar in owed {
                let read = reconcile_calendar_events(
                    provider,
                    &self.store,
                    account,
                    &calendar,
                    worker(),
                    LEASE_TTL,
                )
                .await;
                if read.is_err_and(|err| err.is_busy()) {
                    self.owed.owe(account, &calendar);
                    held = true;
                }
            }
            if held {
                return;
            }
        }
    }
}
