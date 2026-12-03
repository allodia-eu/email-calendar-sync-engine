//! What a pool tells the registry: demand and use keep it from being shed.

use core::time::Duration;
use std::sync::{Arc, atomic::Ordering};

use tokio::sync::Notify;

use super::super::{Dial, ImapPool};
use crate::{
    mock::{MockStream, script},
    transport::Connection,
};

const NEVER_CHECK: Duration = Duration::from_hours(1);

fn dialler() -> Dial<MockStream> {
    Arc::new(|| {
        let (stream, _) = MockStream::new(script(&["* OK [CAPABILITY IMAP4rev1] ready\r\n"]));
        Box::pin(async move { Connection::open(stream).await })
    })
}

#[tokio::test]
async fn a_pool_with_demand_is_not_shed_and_one_without_is() {
    let pool: Arc<ImapPool<MockStream>> = ImapPool::new(dialler(), 5, NEVER_CHECK);
    let connection = pool.acquire().await.expect("a connection");
    drop(connection);
    pool.demand.fetch_add(1, Ordering::SeqCst);
    assert!(
        !pool.shed_parked(),
        "a caller is about to take from the shelf"
    );
    pool.demand.fetch_sub(1, Ordering::SeqCst);
    assert!(pool.shed_parked());
}

#[tokio::test]
async fn a_caller_waiting_on_a_dial_is_demand() {
    let gate = Arc::new(Notify::new());
    let dial: Dial<MockStream> = {
        let (inner, gate) = (dialler(), Arc::clone(&gate));
        Arc::new(move || {
            let (inner, gate) = (Arc::clone(&inner), Arc::clone(&gate));
            Box::pin(async move {
                gate.notified().await;
                inner().await
            })
        })
    };
    let pool = ImapPool::new(dial, 5, NEVER_CHECK);
    let waiting = tokio::spawn({
        let pool = Arc::clone(&pool);
        async move { pool.acquire().await.map(drop) }
    });
    tokio::task::yield_now().await;
    assert_eq!(pool.demand.load(Ordering::SeqCst), 1);
    gate.notify_one();
    waiting.await.unwrap().expect("dialled");
    assert_eq!(
        pool.demand.load(Ordering::SeqCst),
        0,
        "withdrawn when it ends"
    );
}

#[tokio::test]
async fn ending_a_demand_wakes_a_dial_that_skipped_the_pool_for_it() {
    let pool: Arc<ImapPool<MockStream>> = ImapPool::new(dialler(), 5, NEVER_CHECK);
    let rest = Arc::new(Notify::new());
    pool.signal_rest_to(&rest);
    let demand = super::Demand::new(&pool);
    let woken = tokio::spawn({
        let rest = Arc::clone(&rest);
        async move { rest.notified().await }
    });
    tokio::task::yield_now().await;
    assert!(!woken.is_finished());
    drop(demand);
    tokio::time::timeout(Duration::from_secs(5), woken)
        .await
        .expect("woken when the demand ended")
        .unwrap();
}

#[tokio::test]
async fn a_watch_being_reserved_is_demand() {
    let gate = Arc::new(Notify::new());
    let dial: Dial<MockStream> = {
        let (inner, gate) = (dialler(), Arc::clone(&gate));
        Arc::new(move || {
            let (inner, gate) = (Arc::clone(&inner), Arc::clone(&gate));
            Box::pin(async move {
                gate.notified().await;
                inner().await
            })
        })
    };
    let pool = ImapPool::new(dial, 5, NEVER_CHECK);
    let reserving = tokio::spawn({
        let pool = Arc::clone(&pool);
        async move { pool.reserve_watch().await.map(drop) }
    });
    tokio::task::yield_now().await;
    assert_eq!(pool.demand.load(Ordering::SeqCst), 1);
    gate.notify_one();
    reserving.await.unwrap().expect("reserved");
    assert_eq!(pool.demand.load(Ordering::SeqCst), 0);
}
