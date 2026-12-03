//! The registry's promises, over scripted mock streams: a pool is only ever handed to its own
//! subject, the sockets of the process are counted whatever holds them, and what a dial cannot
//! have is waited for under a deadline.

use core::time::Duration;
use std::sync::atomic::{AtomicUsize, Ordering};

use engine_core::error::FailureClass;
use engine_provider::CredentialSubject;

use super::{ImapLimits, PoolKey, Registry};
use crate::{
    config::ImapSecurity,
    error::ImapError,
    mock::{MockStream, script},
    pool::{Dial, ImapPool},
    transport::Connection,
};

type Reg = Registry<MockStream, u32>;

const GREETING: &str = "* OK [CAPABILITY IMAP4rev1] ready\r\n";
/// A rest no test outlives, so a reuse is never checked.
const NEVER_CHECK: Duration = Duration::from_hours(1);

fn key(user: &str) -> PoolKey {
    PoolKey::new(
        "imap.example.com:993",
        "imap.example.com",
        ImapSecurity::ImplicitTls,
        &CredentialSubject::new(user),
    )
}

async fn opened(registry: &Arc<Reg>) -> Connection<MockStream> {
    let socket = registry.socket().await.expect("a socket");
    let (stream, _) = MockStream::new(script(&[GREETING]));
    Connection::open(stream)
        .await
        .expect("open")
        .holding(socket)
}

/// A pool of `registry` whose dials open connections on its sockets, counting them.
fn pool(registry: &Arc<Reg>) -> (Arc<ImapPool<MockStream>>, Arc<AtomicUsize>) {
    let dials = Arc::new(AtomicUsize::new(0));
    let (counter, registry) = (Arc::clone(&dials), Arc::clone(registry));
    let dial: Dial<MockStream> = Arc::new(move || {
        counter.fetch_add(1, Ordering::SeqCst);
        let registry = Arc::clone(&registry);
        Box::pin(async move { Ok(opened(&registry).await) })
    });
    (ImapPool::new(dial, 5, NEVER_CHECK), dials)
}

use std::sync::Arc;

fn registry(limits: ImapLimits) -> Arc<Reg> {
    Registry::new(limits)
}

#[tokio::test]
async fn a_subject_has_its_pool_and_no_other_subject_is_handed_it() {
    let registry = registry(ImapLimits::new());
    let (pool_a, dials_a) = pool(&registry);
    let (pool_b, dials_b) = pool(&registry);
    pool_a.adopt(opened(&registry).await);
    let (kept_a, _) = registry.put(key("a"), Arc::clone(&pool_a), 1);
    assert!(Arc::ptr_eq(&kept_a, &pool_a));
    assert!(registry.get(&key("b")).is_none(), "B has no pool yet");
    let (kept_b, _) = registry.put(key("b"), Arc::clone(&pool_b), 2);
    assert!(!Arc::ptr_eq(&kept_b, &kept_a));
    // B's worker dials its own socket: A's resting connection is not B's to take.
    drop(kept_b.acquire().await.expect("B's worker"));
    assert_eq!(
        (
            dials_a.load(Ordering::SeqCst),
            dials_b.load(Ordering::SeqCst)
        ),
        (0, 1)
    );
    // A's is still resting for A.
    drop(kept_a.acquire().await.expect("A's worker"));
    assert_eq!(dials_a.load(Ordering::SeqCst), 0, "A reused its own");
}

#[tokio::test]
async fn a_second_first_bind_gets_the_pool_the_first_kept() {
    let registry = registry(ImapLimits::new());
    let (first, _) = pool(&registry);
    let (second, _) = pool(&registry);
    registry.put(key("a"), Arc::clone(&first), 1);
    let (won, kept) = registry.put(key("a"), second, 2);
    assert!(Arc::ptr_eq(&won, &first), "one subject, one budget");
    assert_eq!(kept, 1);
}

#[tokio::test(start_paused = true)]
async fn a_full_ceiling_is_waited_for_under_the_dial_deadline_and_then_retryable() {
    let registry = registry(ImapLimits::new().with_process_max(1));
    let held = opened(&registry).await;
    let err = registry
        .socket()
        .await
        .expect_err("the only socket is held");
    assert!(matches!(err, ImapError::Io(_)));
    assert_eq!(err.failure_class(), FailureClass::Retryable);
    drop(held);
    drop(registry.socket().await.expect("freed by the drop"));
}

#[tokio::test(start_paused = true)]
async fn a_resting_connection_is_closed_to_free_a_socket_for_another_subject() {
    let registry = registry(ImapLimits::new().with_process_max(1));
    let (pool_a, dials_a) = pool(&registry);
    pool_a.adopt(opened(&registry).await);
    let (pool_a, _) = registry.put(key("a"), pool_a, 1);
    drop(
        registry
            .socket()
            .await
            .expect("A's resting socket is reclaimed"),
    );
    drop(
        pool_a
            .acquire()
            .await
            .expect("A dials again, its resting socket is gone"),
    );
    assert_eq!(dials_a.load(Ordering::SeqCst), 1, "A had to dial again");
}

#[tokio::test(start_paused = true)]
async fn a_connection_a_worker_holds_is_never_reclaimed() {
    let registry = registry(ImapLimits::new().with_process_max(1));
    let (pool_a, _) = pool(&registry);
    pool_a.adopt(opened(&registry).await);
    let (pool_a, _) = registry.put(key("a"), pool_a, 1);
    let worker = pool_a.acquire().await.expect("A's worker");
    registry.socket().await.expect_err("A's socket is in use");
    drop(worker);
}

#[tokio::test(start_paused = true)]
async fn a_watch_is_never_closed_to_free_a_socket() {
    let registry = registry(ImapLimits::new().with_process_max(1));
    let (pool_a, _) = pool(&registry);
    pool_a.adopt(opened(&registry).await);
    let (pool_a, _) = registry.put(key("a"), pool_a, 1);
    let watch = pool_a.reserve_watch().await.expect("a watch");
    registry
        .socket()
        .await
        .expect_err("the watch holds the socket");
    drop(watch);
}

#[tokio::test(start_paused = true)]
async fn an_idle_pool_nothing_holds_is_forgotten_and_one_in_use_is_kept() {
    let registry = registry(ImapLimits::new().with_idle_ttl(Duration::from_secs(60)));
    let (held, _) = pool(&registry);
    let (loose, _) = pool(&registry);
    let (held, _) = registry.put(key("held"), held, 1);
    drop(registry.put(key("loose"), loose, 2));
    tokio::time::advance(Duration::from_secs(61)).await;
    assert!(registry.get(&key("loose")).is_none(), "idle and unheld");
    assert!(
        registry.get(&key("held")).is_some(),
        "an account still holds it"
    );
    assert_eq!(registry.len(), 1);
    drop(held);
}

#[tokio::test]
async fn a_full_registry_forgets_the_least_recently_bound_pool_nothing_holds() {
    let registry = registry(ImapLimits::new().with_max_subjects(1));
    let (a, _) = pool(&registry);
    let (b, _) = pool(&registry);
    drop(registry.put(key("a"), a, 1));
    drop(registry.put(key("b"), b, 2));
    assert_eq!(registry.len(), 1);
    assert!(registry.get(&key("a")).is_none());
    assert!(registry.get(&key("b")).is_some());
}

#[tokio::test]
async fn a_pool_held_elsewhere_survives_a_full_registry() {
    let registry = registry(ImapLimits::new().with_max_subjects(1));
    let (a, _) = pool(&registry);
    let (b, _) = pool(&registry);
    let (a, _) = registry.put(key("a"), a, 1);
    drop(registry.put(key("b"), b, 2));
    assert_eq!(
        registry.len(),
        2,
        "A is in use, so it stays: one subject, one budget"
    );
    drop(a);
}

#[tokio::test]
async fn forgetting_a_subject_drops_its_pools_only() {
    let registry = registry(ImapLimits::new());
    let (a, _) = pool(&registry);
    let (b, _) = pool(&registry);
    drop(registry.put(key("a"), a, 1));
    drop(registry.put(key("b"), b, 2));
    registry.forget(&CredentialSubject::new("a"));
    assert!(registry.get(&key("a")).is_none());
    assert!(registry.get(&key("b")).is_some());
}

#[tokio::test(start_paused = true)]
async fn a_dial_waiting_on_workers_gets_a_socket_when_one_returns_its_connection_to_the_shelf() {
    let registry = registry(ImapLimits::new().with_process_max(1));
    let (pool_a, _) = pool(&registry);
    pool_a.adopt(opened(&registry).await);
    let (pool_a, _) = registry.put(key("a"), pool_a, 1);
    let worker = pool_a.acquire().await.expect("A's worker");
    let waiting = tokio::spawn({
        let registry = Arc::clone(&registry);
        async move { registry.socket().await.map(drop) }
    });
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!waiting.is_finished(), "the only socket is in use");
    // The worker's connection rests; no permit is released, but it can now be shed.
    drop(worker);
    waiting
        .await
        .expect("task")
        .expect("the waiter reclaimed the resting socket before its deadline");
}

#[tokio::test(start_paused = true)]
async fn the_pool_used_longest_ago_is_shed_first_whatever_its_bind_order() {
    const POOLS: usize = 8;
    let registry = registry(ImapLimits::new().with_process_max(POOLS));
    let mut pools = Vec::new();
    for index in 0..POOLS {
        let (pool, dials) = pool(&registry);
        pool.adopt(opened(&registry).await);
        let (pool, _) = registry.put(key(&format!("user-{index}")), pool, 1);
        pools.push((pool, dials));
        tokio::time::advance(Duration::from_secs(1)).await;
    }
    // Pool 0 was bound first and is used last of all but pool 3, which is never used again.
    for index in (0..POOLS).filter(|index| *index != 3) {
        drop(pools[index].0.acquire().await.expect("a worker"));
        tokio::time::advance(Duration::from_secs(1)).await;
    }
    drop(registry.socket().await.expect("one is shed"));
    for (pool, _) in &pools {
        drop(pool.acquire().await.expect("a worker"));
    }
    let dialled: Vec<usize> = pools
        .iter()
        .map(|(_, dials)| dials.load(Ordering::SeqCst))
        .collect();
    assert_eq!(dialled.iter().sum::<usize>(), 1, "{dialled:?}");
    assert_eq!(dialled[3], 1, "the pool used longest ago lost its socket");
}

#[tokio::test]
async fn the_same_subject_on_another_security_is_another_pool() {
    let registry = registry(ImapLimits::new());
    let (a, _) = pool(&registry);
    let (b, _) = pool(&registry);
    let subject = CredentialSubject::new("a");
    let implicit = PoolKey::new("h:1", "h", ImapSecurity::ImplicitTls, &subject);
    let starttls = PoolKey::new("h:1", "h", ImapSecurity::StartTls, &subject);
    registry.put(implicit, Arc::clone(&a), 1);
    let (kept, _) = registry.put(starttls, Arc::clone(&b), 2);
    assert!(Arc::ptr_eq(&kept, &b));
    assert_eq!(registry.len(), 2);
}
