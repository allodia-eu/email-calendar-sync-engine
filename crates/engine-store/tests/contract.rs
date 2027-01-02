//! The in-memory reference store must satisfy the full store contract.

use engine_store::{ManualClock, contract, mem::MemStore};

#[tokio::test]
async fn in_memory_store_satisfies_contract() {
    contract::run_all(|| {
        let clock = ManualClock::new("2026-01-01T00:00:00Z".parse().expect("valid instant"));
        let store = MemStore::new(clock.clone());
        (store, clock)
    })
    .await;
    contract::run_contacts(|| {
        let clock = ManualClock::new("2026-01-01T00:00:00Z".parse().unwrap());
        (MemStore::new(clock.clone()), clock)
    })
    .await;
}

#[tokio::test]
async fn in_memory_store_rereads_what_another_build_skipped() {
    contract::run_builds(|left, build| {
        let clock = || ManualClock::new("2026-01-01T00:00:00Z".parse().unwrap());
        left.unwrap_or_else(|| MemStore::new(clock()))
            .opened_by(build)
    })
    .await;
}
