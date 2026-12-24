//! Answers that are stored after the attempt that asked for them, or not any more.

use std::{sync::atomic::Ordering, time::Duration};

use engine_oauth::{AttemptResult, Grant, GrantError, SignInReason, Standing};
use engine_provider::Secret;
use serde_json::json;

use crate::{
    issuer::{Fault, REFUSAL, Reuse},
    support::{LIFE, T0, World, a_new_sign_in, eventually, given},
};

/// A grant whose refresh was answered and whose store has been failing since. Tokio's clock stands
/// still, so every wait from here takes no time.
async fn with_an_unsaved_answer(world: &World) -> Grant {
    world.disk.fail_writes_after(1, u64::MAX);
    world.disk.pauses.store(true, Ordering::SeqCst);
    let grant = world.process();
    let error = grant.access_token().await.unwrap_err();
    assert!(matches!(error, GrantError::Store(_)), "{error:?}");
    grant
}

fn results(world: &World) -> Vec<AttemptResult> {
    let events = world.events().into_iter();
    events.map(|event| event.result).collect()
}

const REFRESHED: AttemptResult = AttemptResult::Refreshed { granted: None };

/// The refresh token is the same as before, so the older answer brings nothing that is not there.
#[tokio::test]
async fn an_older_answer_does_not_replace_a_newer_one() {
    let world = World::new(Reuse::NeverReplaced);
    let grant = with_an_unsaved_answer(&world).await;
    tokio::time::resume();
    let newer = given(world.another_process().access_token().await);
    assert_eq!(newer, "at-3");
    // What has become known since stays known.
    let refused = json!({"count": 2, "first": T0 - 60, "last": T0});
    world.disk.edit("refusals", refused);
    let stored = world.disk.json();

    tokio::time::pause();
    world.disk.fail_writes_after(0, 0);
    eventually(|| world.events().len() == 3).await;
    assert_eq!(world.disk.json(), stored);
    assert_eq!(results(&world)[1..], [REFRESHED, AttemptResult::Dropped]);
    grant.finish().await.expect("nothing outstanding");
}

/// The next refresh token exists nowhere else, so it is stored whatever has been stored since.
#[tokio::test]
async fn the_next_refresh_token_is_stored_over_a_record_that_has_changed() {
    let world = World::new(Reuse::Revokes);
    with_an_unsaved_answer(&world).await;
    let sending = json!({"tries": 2, "last": T0 + 5});
    world.disk.edit("sending", sending);
    world.disk.fail_writes_after(0, 0);
    eventually(|| world.events().len() == 2).await;
    assert_eq!(world.disk.json()["refresh_token"], "rt-2");
    assert_eq!(results(&world)[1..], [REFRESHED]);
}

/// An issuer may answer with the access token it gave before.
#[tokio::test]
async fn the_same_access_token_again_is_an_answer() {
    let world = World::with_access(Reuse::NeverReplaced);
    world.clock.pass(LIFE - 30);
    let body = r#"{"access_token":"at-1","expires_in":3600}"#;
    world.issuer.next([Fault::Says("200 OK", "", body)]);
    assert_eq!(given(world.process().access_token().await), "at-1");
    let stored = world.disk.json();
    assert_eq!(stored["expires_at"], T0 + LIFE - 30 + 3600);
    assert_eq!(stored.get("sending"), None);
    assert_eq!(results(&world), [REFRESHED]);
}

/// With the access token there was, and overtaken: its new expiry is not stored, so nothing was
/// refreshed.
#[tokio::test]
async fn the_same_access_token_again_is_not_a_refresh_when_it_is_not_stored() {
    let world = World::with_access(Reuse::NeverReplaced);
    world.clock.pass(LIFE);
    let body = r#"{"access_token":"at-1","expires_in":3600,"scope":"mail"}"#;
    world.issuer.next([Fault::Says("200 OK", "", body)]);
    with_an_unsaved_answer(&world).await;
    // Another process has presented the refresh token since and got no answer.
    let sending = json!({"tries": 2, "last": T0 + LIFE});
    world.disk.edit("sending", sending);
    let stored = world.disk.json();
    world.disk.fail_writes_after(0, 0);
    eventually(|| world.events().len() == 2).await;
    assert_eq!(world.disk.json(), stored);
    assert_eq!(results(&world)[1..], [AttemptResult::Dropped]);
}

/// The answer is stored, and the person has signed in again before the store says so.
#[tokio::test]
async fn an_error_from_before_a_new_sign_in_is_not_held_against_it() {
    let world = World::new(Reuse::NeverReplaced);
    let error = r#"{"error":"invalid_client","error_description":"unknown"}"#;
    world
        .issuer
        .next([Fault::Says("401 Unauthorized", "", error)]);
    world.disk.good_writes.store(1, Ordering::SeqCst);
    world.disk.late_returns.store(1, Ordering::SeqCst);
    let grant = world.process();
    let asking = tokio::spawn({
        let grant = grant.clone();
        async move { grant.access_token().await }
    });
    eventually(|| world.disk.late_returns.load(Ordering::SeqCst) == 0).await;
    let tokens = a_new_sign_in(T0).await;
    grant.sign_in(&tokens, None).await.unwrap();
    world.disk.returns.notify_one();
    assert_eq!(given(asking.await.unwrap()), "at-9");

    // Whatever comes to be wrong with the new one, this issuer has not said why.
    world.disk.edit("failing_since", T0);
    world.disk.edit("notice", true);
    world.clock.pass(24 * 3600);
    let standing = grant.standing().await.unwrap();
    let unexplained = Standing::SignInAgain(SignInReason::Failing(None));
    assert_eq!(standing, unexplained);
}

/// The person signs out, or in again, while the issuer answers.
#[tokio::test]
async fn an_answer_for_a_sign_in_that_is_gone_is_not_called_a_refresh() {
    for (again, refused) in [(false, false), (true, false), (true, true)] {
        let world = World::new(Reuse::Revokes);
        if refused {
            world.issuer.next([REFUSAL]);
        }
        world.issuer.hold();
        let grant = world.process();
        let asking = tokio::spawn({
            let grant = grant.clone();
            async move { grant.access_token().await }
        });
        world.issuer.has_received(1).await;
        if again {
            let tokens = a_new_sign_in(T0).await;
            grant.sign_in(&tokens, None).await.unwrap();
        } else {
            grant.sign_out().await.unwrap();
        }
        world.issuer.release();
        assert_eq!(asking.await.unwrap().is_ok(), again);
        assert_eq!(results(&world), [AttemptResult::Dropped], "{again}");
        assert!(!world.events()[0].asks_to_sign_in);
    }
}

/// The same, for an answer that was waiting for the store.
#[tokio::test]
async fn an_unsaved_answer_of_a_sign_in_that_is_gone_is_dropped_once() {
    let world = World::new(Reuse::Revokes);
    let grant = with_an_unsaved_answer(&world).await;
    grant.sign_out().await.unwrap();
    world.disk.fail_writes_after(0, 0);
    grant.finish().await.unwrap();
    tokio::time::sleep(Duration::from_secs(300)).await;
    assert!(world.disk.is_empty());
    assert_eq!(results(&world)[1..], [AttemptResult::Dropped]);
}

/// The write landed and the store said it had not: with the next refresh token in the record, it
/// is this answer all the same.
#[tokio::test]
async fn an_answer_that_landed_under_a_reported_failure_is_reported_as_it_was() {
    let world = World::new(Reuse::Revokes);
    world.disk.good_writes.store(1, Ordering::SeqCst);
    world.disk.lying_writes.store(1, Ordering::SeqCst);
    assert_eq!(given(world.process().access_token().await), "at-2");
    assert_eq!(results(&world), [REFRESHED]);

    let world = World::new(Reuse::Revokes);
    world.issuer.next([REFUSAL]);
    world.disk.good_writes.store(1, Ordering::SeqCst);
    world.disk.lying_writes.store(1, Ordering::SeqCst);
    assert!(world.process().access_token().await.is_err());
    assert!(matches!(results(&world)[..], [AttemptResult::Refused(_)]));
}

/// The store is asked for the whole time the guard is kept, and often.
#[tokio::test]
async fn a_store_that_fails_fast_is_asked_for_twenty_seconds() {
    let world = World::new(Reuse::Revokes);
    let (began, really) = (tokio::time::Instant::now(), std::time::Instant::now());
    with_an_unsaved_answer(&world).await;
    let took = began.elapsed();
    assert!(took >= Duration::from_secs(20), "{took:?}");
    // Tokio's clock ran with the real one until the first failure.
    let waited = took.saturating_sub(really.elapsed());
    assert!(waited < Duration::from_millis(20_200), "{waited:?}");
    let asked = u64::MAX - world.disk.failing_writes.load(Ordering::SeqCst);
    assert!(asked > 20, "{asked}");
}

/// A store that works on another thread is never done at once, and its own reason is what a host
/// can act on: "the keychain is locked", not "it did not answer in time".
#[tokio::test]
async fn a_store_that_takes_its_time_to_fail_is_quoted() {
    // The last of the longer writes is cut off while it still runs.
    for awaits in [50, 8_000] {
        let world = World::new(Reuse::Revokes);
        world.disk.awaits.store(awaits, Ordering::SeqCst);
        with_an_unsaved_answer(&world).await;
        tokio::time::resume();
        let results = results(&world);
        let [AttemptResult::NotStored(error)] = &results[..] else {
            panic!("{results:?}");
        };
        assert_eq!(error.to_string(), "the disk is full", "{awaits}");
    }
}

/// The last try is given the time to succeed.
#[tokio::test]
async fn a_store_that_takes_its_time_may_succeed_at_the_last_try() {
    let world = World::new(Reuse::Revokes);
    world.disk.awaits.store(500, Ordering::SeqCst);
    world.disk.fail_writes_after(1, u64::MAX);
    world.disk.pauses.store(true, Ordering::SeqCst);
    let grant = world.process();
    let works_again = async {
        eventually(|| !world.disk.pauses.load(Ordering::SeqCst)).await;
        tokio::time::sleep(Duration::from_millis(19_950)).await;
        world.disk.fail_writes_after(0, 0);
    };
    let (token, ()) = tokio::join!(grant.access_token(), works_again);
    assert_eq!(given(token), "at-2");
    assert_eq!(results(&world), [REFRESHED]);
}

#[tokio::test]
async fn a_write_that_never_returns_is_given_up_and_made_again() {
    let world = World::new(Reuse::Revokes);
    with_an_unsaved_answer(&world).await;
    world.disk.fail_writes_after(0, 0);
    world.disk.hanging_writes.store(1, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert_eq!(world.disk.json()["refresh_token"], "rt-2");
    assert_eq!(results(&world)[1..], [REFRESHED]);
    assert_eq!(world.awake.now.load(Ordering::SeqCst), 0);
}

/// A write under way when the time is over is dropped, and the hold with it.
#[tokio::test]
async fn a_later_write_ends_with_the_time_it_was_given() {
    let world = World::new(Reuse::Revokes);
    with_an_unsaved_answer(&world).await;
    let hung = || world.disk.hanging_writes.load(Ordering::SeqCst) == 0;
    let held = || world.awake.now.load(Ordering::SeqCst);

    // Told that it is over.
    world.disk.fail_writes_after(0, 0);
    world.disk.hanging_writes.store(1, Ordering::SeqCst);
    eventually(hung).await;
    assert_eq!(held(), 1);
    world.awake.ends.notify_one();
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(held(), 0);

    // Not told: what it was given is all it takes.
    world.awake.gives.store(3, Ordering::SeqCst);
    world.disk.hanging_writes.store(1, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_secs(8)).await;
    eventually(hung).await;
    assert_eq!(held(), 1);
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(held(), 0);

    tokio::time::sleep(Duration::from_secs(60)).await;
    assert_eq!(world.disk.json()["refresh_token"], "rt-2");
}

/// The answer the task was storing is stored by somebody else, and a newer one waits by then.
#[tokio::test]
async fn a_newer_answer_is_stored_later_as_well() {
    let world = World::new(Reuse::Revokes);
    let grant = with_an_unsaved_answer(&world).await;
    world.disk.fail_writes_after(0, 0);
    world.disk.hanging_writes.store(1, Ordering::SeqCst);
    eventually(|| world.disk.hanging_writes.load(Ordering::SeqCst) == 0).await;
    assert_eq!(given(grant.access_token().await), "at-2");

    tokio::time::resume();
    world.clock.pass(120);
    world.disk.fail_writes_after(2, u64::MAX);
    world.disk.pauses.store(true, Ordering::SeqCst);
    let refused = Secret::new("at-2");
    let newer = grant.access_token_refused(&refused).await;
    assert!(newer.is_err());
    world.disk.fail_writes_after(0, 0);
    tokio::time::sleep(Duration::from_secs(120)).await;
    assert_eq!(world.disk.json()["refresh_token"], "rt-3");
}

#[tokio::test]
async fn finish_stores_only_in_time_it_was_given() {
    let world = World::new(Reuse::Revokes);
    let grant = with_an_unsaved_answer(&world).await;
    world.disk.fail_writes_after(0, 0);
    world.awake.refuses.store(true, Ordering::SeqCst);
    let error = grant.finish().await.unwrap_err();
    assert!(matches!(error, GrantError::Suspending), "{error:?}");
    assert_eq!(world.disk.json()["refresh_token"], "rt-1");

    world.awake.refuses.store(false, Ordering::SeqCst);
    world.disk.hanging_writes.store(1, Ordering::SeqCst);
    let ending = async {
        eventually(|| world.disk.hanging_writes.load(Ordering::SeqCst) == 0).await;
        assert_eq!(world.awake.now.load(Ordering::SeqCst), 1);
        world.awake.ends.notify_one();
    };
    let (finished, ()) = tokio::join!(grant.finish(), ending);
    let error = finished.unwrap_err();
    assert!(matches!(error, GrantError::Suspending), "{error:?}");
    assert_eq!(world.awake.now.load(Ordering::SeqCst), 0);

    grant.finish().await.expect("the store works again");
    assert_eq!(world.disk.json()["refresh_token"], "rt-2");
    assert_eq!(results(&world)[1..], [REFRESHED]);
}

/// The task that stores later was quicker: there is one answer and one report of it.
#[tokio::test]
async fn an_answer_stored_by_another_task_is_reported_once() {
    let world = World::new(Reuse::Revokes);
    let grant = with_an_unsaved_answer(&world).await;
    world.disk.fail_writes_after(0, 0);
    world.disk.hanging_writes.store(1, Ordering::SeqCst);
    grant.finish().await.expect("stored by the other task");
    assert_eq!(world.disk.json()["refresh_token"], "rt-2");
    assert_eq!(results(&world)[1..], [REFRESHED]);
}
