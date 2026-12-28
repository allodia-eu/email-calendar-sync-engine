//! The host wall-clock [`Clock`] for production engines.

use core::time::Duration;

use engine_core::time::UtcDateTime;
use engine_store::Clock;
use time::OffsetDateTime;

/// A [`Clock`] backed by the host's real-time clock.
///
/// `engine-store` ships only
/// [`ManualClock`](engine_store::ManualClock) for deterministic tests; a real host
/// needs wall-clock time to expire leases. This is that source, kept in
/// `engine-api` so `engine-store` never reads the system clock itself — the
/// engine's time source stays one injected seam (`north-star.md`).
///
/// It keeps the fraction of the second. The store asks whether a change was accepted before a
/// pass began reading, and the two are often within one second: cut to whole seconds they would
/// read as the same instant.
///
/// This is a wall clock, so it is **not** monotonic: an NTP or manual adjustment can step it
/// backwards; lease safety across such a step rests on the TTL plus the `StaleLease`
/// re-claim in the sync loop (`store-and-sync.md`), not on any ordering guarantee
/// from this clock.
#[derive(Debug)]
pub(crate) struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> UtcDateTime {
        let now = OffsetDateTime::now_utc();
        UtcDateTime::new(
            now.year(),
            u8::from(now.month()),
            now.day(),
            now.hour(),
            now.minute(),
            now.second(),
        )
        .ok()
        .and_then(|second| second.checked_add(Duration::from_nanos(now.nanosecond().into())))
        .expect("a civil UTC time from the system clock is always representable")
    }
}

#[cfg(test)]
mod tests {
    use engine_core::{
        ids::{AccountId, ProviderKey},
        mail::Message,
        sync::{JmapDataType, SyncScope, SyncState, SyncUpdate},
        write::{IdempotencyKey, PendingOp, PendingOpKind, PendingOutcome, ResourceKey},
    };
    use engine_store::{
        ApplyBatch, DerivedWrite, LeaseRequest, PendingOpClaim, Store, StoreRead, WorkerId,
        mem::MemStore,
    };
    use store_sqlite::SqliteStore;

    use super::*;

    #[test]
    fn now_is_a_plausible_recent_instant() {
        // A wall clock is not monotonic (NTP can step it), so we assert only that it
        // reads as a sane recent instant — not that successive reads increase.
        let now = SystemClock.now();
        assert!(now.year() >= 2024, "implausible clock: {now}");
        // The Debug form names the type (and exercises the derive).
        assert_eq!(format!("{SystemClock:?}"), "SystemClock");
    }

    /// A sync that claims its folder, and a move the server accepts right after, in the same
    /// second: what the sync read may lack the move, so only the next sync takes it off the list.
    async fn a_move_accepted_after_a_sync_began_outlasts_it<S: Store + StoreRead>(store: S) {
        let account = AccountId::try_from("acct").unwrap();
        let scope = SyncScope::JmapType {
            account: account.clone(),
            data_type: JmapDataType::Email,
        };
        let request = || LeaseRequest::new(WorkerId::new("w"), Duration::from_mins(5));
        let key = ProviderKey::new("m1").unwrap();
        let op = PendingOp::new(
            IdempotencyKey::new("move").unwrap(),
            PendingOpKind::MailEdit,
            ResourceKey::of_message(&key),
            serde_json::json!({}),
        );
        let op = store.enqueue_pending_op(account.clone(), op).await.unwrap();
        for listed in [1, 0] {
            let sync = store.claim_sync_scope(account.clone(), &scope, request());
            let sync = sync.await.unwrap().lease;
            std::thread::sleep(Duration::from_millis(2));
            let send = store.claim_pending_op(account.clone(), op, request());
            if let PendingOpClaim::Leased(send) = send.await.unwrap() {
                let provider_key = key.clone();
                let accepted = PendingOutcome::Succeeded { provider_key };
                store.mark_pending_op(&send.lease, accepted).await.unwrap();
            }
            let began = sync.expiry().checked_sub(request().ttl).unwrap();
            let update = SyncUpdate::<Message>::delta(vec![], vec![]);
            let (derived, cursor) = (DerivedWrite::empty(), SyncState::new("s"));
            let batch = ApplyBatch::new(&update, &derived, &[], &cursor).observed_from(began);
            store.apply_sync_update(&sync, batch).await.unwrap();
            store.release_sync_scope(sync).await.unwrap();
            let rows = store.list_mail_edits(account.clone()).await.unwrap();
            assert_eq!(rows.len(), listed);
        }
    }

    #[tokio::test]
    async fn a_move_accepted_after_a_sync_began_outlasts_it_in_either_store() {
        a_move_accepted_after_a_sync_began_outlasts_it(MemStore::new(SystemClock)).await;
        let sqlite = SqliteStore::open_in_memory(SystemClock).unwrap();
        a_move_accepted_after_a_sync_began_outlasts_it(sqlite).await;
    }
}
