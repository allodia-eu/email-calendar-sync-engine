//! A system that suspends processes, and what an attempt does with the time it gives.

use std::sync::atomic::Ordering;

use engine_oauth::{AttemptResult, GrantError};
use serde_json::json;

use crate::{
    issuer::Reuse,
    support::{LIFE, T0, World, given},
};

#[tokio::test]
async fn nothing_begins_when_the_system_gives_no_time() {
    let world = World::new(Reuse::Revokes);
    let before = world.disk.json();
    world.awake.refuses.store(true, Ordering::SeqCst);
    let grant = world.process();
    let error = grant.access_token().await.unwrap_err();
    assert!(matches!(error, GrantError::Suspending), "{error:?}");
    assert_eq!(world.disk.json(), before);
    assert_eq!(world.issuer.bytes(), 0);
    world.awake.refuses.store(false, Ordering::SeqCst);
    assert_eq!(given(grant.access_token().await), "at-2");
}

/// A token that works needs no time at all.
#[tokio::test]
async fn a_stored_token_is_given_without_asking_for_time() {
    let world = World::with_access(Reuse::Revokes);
    world.awake.refuses.store(true, Ordering::SeqCst);
    let grant = world.process();
    assert_eq!(given(grant.access_token().await), "at-1");
    world.clock.pass(LIFE * 3 / 4);
    assert_eq!(given(grant.access_token().await), "at-1");
    grant.finish().await.unwrap();
    assert_eq!(world.issuer.bytes(), 0);
}

#[tokio::test]
async fn no_token_goes_out_with_under_ten_seconds_left() {
    let world = World::new(Reuse::Revokes);
    let before = world.disk.json();
    world.awake.gives.store(9, Ordering::SeqCst);
    let grant = world.process();
    let error = grant.access_token().await.unwrap_err();
    assert!(matches!(error, GrantError::Suspending), "{error:?}");
    assert_eq!(world.disk.json(), before);
    assert_eq!(world.issuer.bytes(), 0);
    world.awake.gives.store(10, Ordering::SeqCst);
    assert_eq!(given(grant.access_token().await), "at-2");
}

/// The time ran down while the connection came up.
#[tokio::test]
async fn the_time_left_is_asked_again_before_the_first_byte() {
    let world = World::new(Reuse::Revokes);
    world.awake.gives.store(10, Ordering::SeqCst);
    world.awake.runs_down.store(true, Ordering::SeqCst);
    let error = world.process().access_token().await.unwrap_err();
    assert!(matches!(error, GrantError::Suspending), "{error:?}");
    assert_eq!(world.issuer.bytes(), 0);
    assert_eq!(world.disk.json().get("sending"), None);
    let events = world.events();
    assert!(matches!(events[0].result, AttemptResult::Withheld(_)));
}

#[tokio::test]
async fn an_attempt_gives_up_before_the_process_is_suspended() {
    let world = World::new(Reuse::SameSuccessor);
    world.issuer.hold();
    let grant = world.process();
    let asking = tokio::spawn(async move { grant.access_token().await });
    world.issuer.has_received(1).await;
    world.awake.ends.notify_one();
    let error = asking.await.unwrap().unwrap_err();
    assert!(matches!(error, GrantError::Suspending), "{error:?}");
    // The guard first and the hold last, so no lock is in the hands of a suspended process.
    assert!(!world.guard.is_held());
    assert_eq!(world.awake.now.load(Ordering::SeqCst), 0);
    assert!(!world.awake.out_of_order.load(Ordering::SeqCst));
    let sent = json!({"tries": 1, "last": T0});
    assert_eq!(world.disk.json()["sending"], sent);

    world.issuer.release();
    world.clock.pass(20);
    assert_eq!(given(world.process().access_token().await), "at-3");
    assert_eq!(world.issuer.presented(), ["rt-1", "rt-1"]);
}
