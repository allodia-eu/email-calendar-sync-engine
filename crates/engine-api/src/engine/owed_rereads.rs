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

use engine_core::{
    ids::{AccountId, CalendarId, ContactId},
    sync::SyncScope,
};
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

/// What a calendar write owes: the calendar's events to read again, in the scope the writer's
/// provider reads them under. A pass reads the debt only through a provider that names that
/// scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct OwedCalendar {
    pub(super) calendar: CalendarId,
    pub(super) scope: SyncScope,
}

/// What a contact write owes: the card to read again, or to find gone, in the scope the
/// writer's provider reads it under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct OwedCard {
    pub(super) contact: ContactId,
    pub(super) deleted: bool,
    pub(super) scope: SyncScope,
}

#[derive(Debug)]
struct Ledger<K> {
    /// Stamps each time a debt is recorded, so a read can tell its own entry from a later one.
    next: u64,
    entries: Vec<(AccountId, K, u64)>,
}

/// The debts of one kind of scope, each under the account that owes it.
#[derive(Debug)]
pub(super) struct Owed<K>(Mutex<Ledger<K>>);

impl<K> Default for Owed<K> {
    fn default() -> Self {
        Self(Mutex::new(Ledger {
            next: 0,
            entries: Vec::new(),
        }))
    }
}

impl<K: PartialEq + Clone> Owed<K> {
    fn ledger(&self) -> std::sync::MutexGuard<'_, Ledger<K>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Records the debt, or renews it with a newer stamp, and returns the stamp.
    fn owe(&self, account: &AccountId, key: &K) -> u64 {
        let mut ledger = self.ledger();
        ledger.next += 1;
        let stamp = ledger.next;
        match ledger
            .entries
            .iter_mut()
            .find(|(a, k, _)| a == account && k == key)
        {
            Some(entry) => entry.2 = stamp,
            None => ledger.entries.push((account.clone(), key.clone(), stamp)),
        }
        stamp
    }

    /// Clears the debt recorded under `stamp`. A debt renewed since, by a write that landed
    /// after the read that just ended began, stays.
    fn forgive(&self, account: &AccountId, key: &K, stamp: u64) {
        self.ledger()
            .entries
            .retain(|(a, k, s)| a != account || k != key || *s != stamp);
    }

    /// Removes and returns the account's debts that `mine` accepts.
    fn take(&self, account: &AccountId, mine: impl Fn(&K) -> bool) -> Vec<K> {
        let mut ledger = self.ledger();
        let (taken, kept) = core::mem::take(&mut ledger.entries)
            .into_iter()
            .partition::<Vec<_>, _>(|(a, k, _)| a == account && mine(k));
        ledger.entries = kept;
        taken.into_iter().map(|(_, key, _)| key).collect()
    }

    /// Runs `attempt`, the re-read after a write, again for a short while while another pass
    /// holds the scope; if it is still held, the debt stays and the caller gets
    /// [`ApiError::Busy`].
    ///
    /// The debt is recorded before **every** attempt, so a pass that ends during one finds it
    /// and does not rely on a later attempt to cover it.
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
        loop {
            let stamp = self.owe(account, key);
            let err = match attempt().await {
                Ok(done) => {
                    self.forgive(account, key, stamp);
                    return Ok(done);
                }
                Err(err) => err,
            };
            if !err.is_busy() {
                self.forgive(account, key, stamp);
                return Err(map_sync_error(err));
            }
            let Some(pause) = pauses.next() else {
                return Err(ApiError::Busy);
            };
            tokio::time::sleep(*pause).await;
        }
    }
}

impl Engine {
    /// Re-reads one calendar's events after a write the server has accepted, then reads
    /// whatever other writes found held meanwhile.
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
        let key = OwedCalendar {
            calendar: calendar.clone(),
            scope: provider.event_scope(account, calendar),
        };
        let result = self
            .owed
            .retry_while_held(account, &key, || {
                reconcile_calendar_events(
                    provider,
                    &self.store,
                    account,
                    calendar,
                    worker(),
                    LEASE_TTL,
                )
            })
            .await;
        // A write that landed while this read held the scope owes, and this read began before it.
        self.settle_owed_rereads(provider, account).await;
        result
    }

    /// Reads every event scope of `account` that a write found held, once each.
    ///
    /// Run by a pass over event scopes after it has released its own, with the provider the
    /// pass used: a debt is read only through a provider that names the scope it was owed in.
    /// A scope still held is left owed for the pass that holds it; a read that fails is
    /// dropped, as the next sync reads past the cursor anyway.
    pub(super) async fn settle_owed_rereads<P: Provider>(&self, provider: &P, account: &AccountId) {
        loop {
            let owed = self.owed.take(account, |owed| {
                provider.event_scope(account, &owed.calendar) == owed.scope
            });
            if owed.is_empty() {
                return;
            }
            let mut held = false;
            for debt in owed {
                let read = reconcile_calendar_events(
                    provider,
                    &self.store,
                    account,
                    &debt.calendar,
                    worker(),
                    LEASE_TTL,
                )
                .await;
                if read.is_err_and(|err| err.is_busy()) {
                    self.owed.owe(account, &debt);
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
        contact: &ContactId,
        deleted: bool,
    ) -> Result<engine_sync::ContactReconcileReport, ApiError> {
        let key = OwedCard {
            contact: contact.clone(),
            deleted,
            scope: provider.contact_scope(account),
        };
        let result = self
            .owed_cards
            .retry_while_held(account, &key, || {
                self.reconcile_card(provider, account, &key)
            })
            .await;
        self.settle_owed_cards(provider, account).await;
        result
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
            let owed = self.owed_cards.take(account, |owed| {
                provider.contact_scope(account) == owed.scope
            });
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

#[cfg(test)]
mod tests {
    use super::*;

    fn account() -> AccountId {
        AccountId::try_from("acct").unwrap()
    }

    fn key() -> u8 {
        7
    }

    #[test]
    fn a_debt_renewed_since_is_not_forgiven_by_an_older_read() {
        let owed = Owed::<u8>::default();
        let first = owed.owe(&account(), &key());
        let second = owed.owe(&account(), &key());
        owed.forgive(&account(), &key(), first);
        assert_eq!(owed.take(&account(), |_| true), vec![key()]);
        let third = owed.owe(&account(), &key());
        owed.forgive(&account(), &key(), third);
        assert_eq!(owed.take(&account(), |_| true).len(), 0);
        assert_ne!(first, second);
    }

    #[tokio::test(start_paused = true)]
    async fn the_debt_exists_before_every_attempt_to_claim() {
        let owed = Owed::<u8>::default();
        let mut attempts = 0;
        let result: Result<(), _> = owed
            .retry_while_held(&account(), &key(), || {
                attempts += 1;
                assert_eq!(
                    owed.ledger().entries.len(),
                    1,
                    "a holder that releases during this attempt must find the debt"
                );
                async { Err(SyncError::Store(engine_store::StoreError::ScopeHeld)) }
            })
            .await;
        assert!(matches!(result, Err(ApiError::Busy)));
        assert_eq!(attempts, GRACE.len() + 1);
        assert_eq!(
            owed.ledger().entries.len(),
            1,
            "and it stays after the last attempt"
        );
    }
}
