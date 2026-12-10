//! Scopes a calendar or contact write could not re-read because another pass held them.
//!
//! A write returns a receipt, and the store learns the server's copy from a read made after it
//! (a delta of the event scope, a fetch of the card). A pass that holds the scope when the
//! write lands may have begun its own read earlier: it commits what it read before the write
//! and settles without it, and nothing would read again. So a write that finds the scope held
//! records the debt here, and every pass this engine runs over that kind of scope ends by
//! reading what is owed.
//!
//! The record lives in the engine, not the store: a pass of another process on the same store
//! never settles it, and a restart forgets it. Both leave the store stale until the next
//! sync, the one thing that always reads past a cursor.

use core::{future::Future, time::Duration};
use std::sync::Mutex;

use engine_core::ids::{AccountId, CalendarId, ContactId};
use engine_provider::{ContactsProvider, Provider};
use engine_sync::{
    EventSyncReport, SyncError, reconcile_calendar_events, reconcile_contact_card,
    reconcile_contact_deletion,
};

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

/// What a contact write owes: the card to read again, or to find gone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct OwedCard {
    pub(super) contact: ContactId,
    pub(super) deleted: bool,
}

/// The debts of one kind of scope, each under the account that owes it.
#[derive(Debug)]
pub(super) struct Owed<K>(Mutex<Vec<(AccountId, K)>>);

impl<K> Default for Owed<K> {
    fn default() -> Self {
        Self(Mutex::new(Vec::new()))
    }
}

impl<K: PartialEq + Clone> Owed<K> {
    fn list(&self) -> std::sync::MutexGuard<'_, Vec<(AccountId, K)>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn owe(&self, account: &AccountId, key: &K) {
        let mut owed = self.list();
        if !owed.iter().any(|(a, k)| a == account && k == key) {
            owed.push((account.clone(), key.clone()));
        }
    }

    fn forgive(&self, account: &AccountId, key: &K) {
        self.list().retain(|(a, k)| a != account || k != key);
    }

    fn take(&self, account: &AccountId) -> Vec<K> {
        let mut owed = self.list();
        let (mine, rest) = core::mem::take(&mut *owed)
            .into_iter()
            .partition::<Vec<_>, _>(|(a, _)| a == account);
        *owed = rest;
        mine.into_iter().map(|(_, key)| key).collect()
    }

    /// Runs `attempt`, the re-read after a write, again for a short while while another pass
    /// holds the scope; if it is still held, the debt is recorded and the caller gets
    /// [`ApiError::Busy`].
    ///
    /// The debt is recorded before the first retry, so a pass that ends between two attempts
    /// finds it.
    async fn retry_while_held<T, F, Fut>(
        &self,
        account: &AccountId,
        key: &K,
        mut attempt: F,
    ) -> Result<T, ApiError>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<T, SyncError>>,
    {
        let mut pauses = GRACE.iter();
        let mut owed = false;
        loop {
            let err = match attempt().await {
                Ok(done) => {
                    if owed {
                        self.forgive(account, key);
                    }
                    return Ok(done);
                }
                Err(err) => err,
            };
            if !err.is_busy() {
                if owed {
                    self.forgive(account, key);
                }
                return Err(map_sync_error(err));
            }
            self.owe(account, key);
            owed = true;
            let Some(pause) = pauses.next() else {
                return Err(ApiError::Busy);
            };
            tokio::time::sleep(*pause).await;
        }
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
        self.owed
            .retry_while_held(account, calendar, || {
                reconcile_calendar_events(
                    provider,
                    &self.store,
                    account,
                    calendar,
                    worker(),
                    LEASE_TTL,
                )
            })
            .await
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

    /// Reads one card again (or finds it gone) after a contact write the server has accepted,
    /// on the terms of [`reconcile_written_calendar`](Self::reconcile_written_calendar).
    pub(super) async fn reconcile_written_card<P: ContactsProvider>(
        &self,
        provider: &P,
        account: &AccountId,
        card: &OwedCard,
    ) -> Result<engine_sync::ContactReconcileReport, ApiError> {
        self.owed_cards
            .retry_while_held(account, card, || {
                self.reconcile_card(provider, account, card)
            })
            .await
    }

    async fn reconcile_card<P: ContactsProvider>(
        &self,
        provider: &P,
        account: &AccountId,
        card: &OwedCard,
    ) -> Result<engine_sync::ContactReconcileReport, SyncError> {
        if card.deleted {
            reconcile_contact_deletion(
                provider,
                &self.store,
                account,
                &card.contact,
                worker(),
                LEASE_TTL,
            )
            .await
        } else {
            reconcile_contact_card(
                provider,
                &self.store,
                account,
                &card.contact,
                worker(),
                LEASE_TTL,
            )
            .await
        }
    }

    /// Reads every card of `account` that a contact write found held, once each, on the terms
    /// of [`settle_owed_rereads`](Self::settle_owed_rereads).
    pub(super) async fn settle_owed_cards<P: ContactsProvider>(
        &self,
        provider: &P,
        account: &AccountId,
    ) {
        loop {
            let owed = self.owed_cards.take(account);
            if owed.is_empty() {
                return;
            }
            let mut held = false;
            for card in owed {
                let read = self.reconcile_card(provider, account, &card).await;
                if read.is_err_and(|err| err.is_busy()) {
                    self.owed_cards.owe(account, &card);
                    held = true;
                }
            }
            if held {
                return;
            }
        }
    }
}
