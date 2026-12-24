//! Many callers, many processes, one presenter of the refresh token.

use std::{sync::atomic::Ordering, time::Duration};

use engine_oauth::{Grant, GrantError, LONGEST_HOLD};
use engine_provider::Secret;
use futures_util::future::join_all;

use crate::{
    issuer::Reuse,
    support::{LIFE, T0, World, given},
};

#[tokio::test]
async fn any_number_of_callers_share_one_request() {
    let world = World::new(Reuse::Revokes);
    let grant = world.process();
    let callers = (0..20).map(|_| grant.access_token());
    for result in join_all(callers).await {
        assert_eq!(given(result), "at-2");
    }
    assert_eq!(world.issuer.requests(), 1);
    // One attempt, not twenty that queued for the guard.
    assert_eq!(world.awake.ever.load(Ordering::SeqCst), 1);
}

/// The second reads the record again once it has the guard, and finds it done.
#[tokio::test]
async fn processes_that_share_a_store_share_one_request() {
    let world = World::new(Reuse::Revokes);
    let processes: Vec<_> = (0..4).map(|_| world.process()).collect();
    for result in join_all(processes.iter().map(Grant::access_token)).await {
        assert_eq!(given(result), "at-2");
    }
    assert_eq!(world.issuer.requests(), 1);
}

#[tokio::test]
async fn a_refused_token_is_replaced_by_one_request_for_all_who_were_refused_it() {
    let world = World::with_access(Reuse::Revokes);
    world.clock.pass(600);
    let refused = Secret::new("at-1");
    let (one, other) = (world.process(), world.process());
    let results = tokio::join!(
        one.access_token_refused(&refused),
        one.access_token_refused(&refused),
        other.access_token_refused(&refused),
    );
    for result in [results.0, results.1, results.2] {
        assert_eq!(given(result), "at-2");
    }
    // One who comes later with the old token is given the new one.
    assert_eq!(given(one.access_token_refused(&refused).await), "at-2");
    assert_eq!(world.issuer.requests(), 1);
}

#[tokio::test]
async fn a_token_refused_as_soon_as_it_is_issued_is_not_replaced_yet() {
    let world = World::with_access(Reuse::Revokes);
    world.clock.pass(30);
    let grant = world.process();
    let refused = Secret::new("at-1");
    for _ in 0..3 {
        match grant.access_token_refused(&refused).await {
            Err(GrantError::Waiting { until }) => assert_eq!(until.as_unix(), T0 + 120),
            other => panic!("{other:?}"),
        }
    }
    // Every other caller waits as well: the token is known to be bad.
    assert!(grant.access_token().await.is_err());
    assert_eq!(world.issuer.requests(), 0);
    world.clock.pass(90);
    assert_eq!(given(grant.access_token().await), "at-2");
}

/// The refresh under way began before the refusal and brings another token: that is the answer.
#[tokio::test]
async fn a_refusal_during_a_refresh_waits_for_it() {
    let world = World::with_access(Reuse::Revokes);
    world.clock.pass(LIFE * 3 / 4);
    world.issuer.hold();
    let grant = world.process();
    assert_eq!(given(grant.access_token().await), "at-1");
    world.issuer.has_received(1).await;
    let refused = Secret::new("at-1");
    let release = async {
        tokio::task::yield_now().await;
        world.issuer.release();
    };
    let (result, ()) = tokio::join!(grant.access_token_refused(&refused), release);
    assert_eq!(given(result), "at-2");
    assert_eq!(world.issuer.requests(), 1);
}

#[tokio::test]
async fn without_the_guard_nothing_is_presented_and_a_working_token_still_is() {
    let world = World::with_access(Reuse::Revokes);
    world.guard.broken.store(true, Ordering::SeqCst);
    let grant = world.process();
    world.clock.pass(LIFE - 30);
    assert_eq!(given(grant.access_token().await), "at-1");
    // The one a server refused is not handed back to the caller it was refused.
    let refused = grant.access_token_refused(&Secret::new("at-1")).await;
    assert!(matches!(refused, Err(GrantError::Guard(_))));
    world.clock.pass(30);
    let error = grant.access_token().await.unwrap_err();
    assert!(matches!(error, GrantError::Guard(_)), "{error:?}");
    assert_eq!(world.issuer.requests(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_guard_that_never_comes_free_is_not_waited_for_for_ever() {
    let world = World::new(Reuse::Revokes);
    let elsewhere = world.guard.elsewhere().await;
    let grant = world.process();
    let began = tokio::time::Instant::now();
    let error = grant.access_token().await.unwrap_err();
    assert!(matches!(error, GrantError::Guard(_)), "{error:?}");
    assert_eq!(began.elapsed(), LONGEST_HOLD + Duration::from_secs(20));
    tokio::time::resume();
    drop(elsewhere);
    assert_eq!(given(grant.access_token().await), "at-2");
}
