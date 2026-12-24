//! Stores that fail, and records that change, between the judgement and the stored answer.

use std::sync::atomic::Ordering;

use engine_oauth::{AttemptResult, GrantError};
use engine_provider::Secret;
use serde_json::{Value, json};

use crate::{
    issuer::{Fault, REFUSAL, Reuse},
    support::{LIFE, T0, World, eventually, given},
};

/// Edits the record as another process that got there first.
fn changed(record: &mut Option<Vec<u8>>, members: &[(&str, Value)]) {
    let bytes = record.as_deref().expect("a record");
    let mut json: Value = serde_json::from_slice(bytes).expect("JSON");
    for (member, value) in members {
        json[*member] = value.clone();
    }
    *record = Some(json.to_string().into_bytes());
}

/// The successor of a spent refresh token exists once, in the process that asked. The others wait
/// for the guard until it is stored, whatever the store does meanwhile.
#[tokio::test]
async fn an_answer_the_store_refuses_is_stored_before_another_process_may_ask() {
    let world = World::new(Reuse::Revokes);
    world.disk.fail_writes_after(1, 3);
    world.issuer.hold();
    let (one, other) = (world.process(), world.another_process());
    let first = tokio::spawn(async move { one.access_token().await });
    world.issuer.has_received(1).await;
    let second = tokio::spawn(async move { other.access_token().await });
    world.issuer.release();
    assert_eq!(given(first.await.unwrap()), "at-2");
    assert_eq!(given(second.await.unwrap()), "at-2");
    assert_eq!(world.issuer.presented(), ["rt-1"]);
}

/// A store that stays broken past the time a guard is held: the answer is stored without anybody
/// asking for it, and nobody has the token before.
#[tokio::test]
async fn an_answer_is_stored_later_without_another_caller() {
    let world = World::new(Reuse::Revokes);
    world.disk.fail_writes_after(1, u64::MAX);
    world.disk.pauses.store(true, Ordering::SeqCst);
    let grant = world.process();
    let error = grant.access_token().await.unwrap_err();
    assert!(matches!(error, GrantError::Store(_)), "{error:?}");
    assert!(!world.guard.is_held());
    assert_eq!(world.disk.json()["refresh_token"], "rt-1");
    let events = world.events();
    assert_eq!(events.len(), 1);
    assert!(matches!(events[0].result, AttemptResult::NotStored(_)));

    // The host drops its handle; the answer is not dropped with it.
    drop(grant);
    world.disk.fail_writes_after(0, 0);
    eventually(|| world.disk.json()["refresh_token"] == "rt-2").await;
    tokio::time::resume();
    let events = world.events();
    assert_eq!(events[1].result, AttemptResult::Refreshed { granted: None });
    assert_eq!(given(world.another_process().access_token().await), "at-2");
    assert_eq!(world.issuer.requests(), 1);
}

#[tokio::test]
async fn an_answer_kept_in_memory_comes_before_the_schedule() {
    let world = World::new(Reuse::Revokes);
    // Three earlier requests went unanswered, so the next one after this would be a while.
    let sending = json!({"tries": 3, "last": T0 - 60});
    world.disk.edit("sending", sending);
    world.disk.fail_writes_after(1, u64::MAX);
    world.disk.pauses.store(true, Ordering::SeqCst);
    let grant = world.process();
    assert!(grant.access_token().await.is_err());
    // Still broken, so still nothing is presented.
    let error = grant.access_token().await.unwrap_err();
    assert!(matches!(error, GrantError::Store(_)), "{error:?}");
    let error = grant.finish().await.unwrap_err();
    assert!(matches!(error, GrantError::Store(_)), "{error:?}");
    world.disk.fail_writes_after(0, 0);
    assert_eq!(given(grant.access_token().await), "at-2");
    grant.finish().await.expect("nothing outstanding");
    assert_eq!(world.issuer.requests(), 1);
}

/// The write landed and the store said it had not. Made again, it would count one refusal twice,
/// and three of those are what a person is asked for.
#[tokio::test]
async fn a_write_that_landed_and_reported_a_failure_counts_once() {
    // Once as the first request, and once after one that is still unanswered.
    for earlier in [Value::Null, json!({"tries": 1, "last": T0 - 60})] {
        let world = World::new(Reuse::Refuses);
        world.disk.edit("sending", earlier);
        world.issuer.next([REFUSAL]);
        world.disk.good_writes.store(1, Ordering::SeqCst);
        world.disk.lying_writes.store(1, Ordering::SeqCst);
        assert!(world.process().access_token().await.is_err());
        assert_eq!(world.disk.json()["refusals"]["count"], 1);
        assert_eq!(world.events().len(), 1);
    }

    // Tokens stay as they were written, the pause after a recovery included.
    let world = World::new(Reuse::NeverReplaced);
    let sending = json!({"tries": 1, "last": T0 - 60});
    world.disk.edit("sending", sending);
    world.disk.good_writes.store(1, Ordering::SeqCst);
    world.disk.lying_writes.store(1, Ordering::SeqCst);
    assert_eq!(given(world.process().access_token().await), "at-2");
    assert_eq!(world.disk.json()["recovered_at"], T0);
}

/// The guard ran out while this process slept between judging the record and writing to it, and
/// another has presented the token since.
#[tokio::test]
async fn a_process_that_was_overtaken_presents_nothing() {
    let sent = json!({"tries": 1, "last": T0});
    let refused = json!({"count": 1, "first": T0, "last": T0});
    for (member, value) in [
        ("sending", sent),
        ("not_before", json!(T0 + 600)),
        ("refusals", refused),
    ] {
        let world = World::new(Reuse::Revokes);
        let theirs = (member, value.clone());
        world.disk.meddle(move |record| changed(record, &[theirs]));
        let error = world.process().access_token().await.unwrap_err();
        assert!(
            matches!(error, GrantError::Replaced | GrantError::Waiting { .. }),
            "{member}: {error:?}"
        );
        assert_eq!(world.issuer.bytes(), 0, "{member}");
        assert_eq!(world.disk.json()[member], value, "left as it was");
        let events = world.events();
        assert!(matches!(events[0].result, AttemptResult::Withheld(_)));
    }
}

#[tokio::test]
async fn a_process_that_was_overtaken_uses_what_the_other_got() {
    let world = World::new(Reuse::NeverReplaced);
    world.disk.meddle(|record| {
        let theirs = [
            ("access_token", json!("at-theirs")),
            ("obtained_at", json!(T0)),
            ("expires_at", json!(T0 + LIFE)),
        ];
        changed(record, &theirs);
    });
    assert_eq!(given(world.process().access_token().await), "at-theirs");
    assert_eq!(world.issuer.bytes(), 0);
}

/// A server refusing the access token meanwhile changes nothing about the refresh token.
#[tokio::test]
async fn an_access_token_refused_meanwhile_does_not_stop_a_refresh() {
    let world = World::with_access(Reuse::Revokes);
    world.clock.pass(LIFE - 30);
    world
        .disk
        .meddle(|record| changed(record, &[("access_refused", json!(true))]));
    assert_eq!(given(world.process().access_token().await), "at-2");
}

#[tokio::test]
async fn a_sign_out_between_the_connection_and_the_commit_sends_nothing() {
    let world = World::new(Reuse::Revokes);
    world.disk.meddle(|record| *record = None);
    let error = world.process().access_token().await.unwrap_err();
    assert!(matches!(error, GrantError::SignedOut), "{error:?}");
    assert_eq!(world.issuer.bytes(), 0);
    assert!(world.disk.is_empty());
}

/// A claim that ends by itself is not outlived: past half its life nothing is presented under it.
#[tokio::test(start_paused = true)]
async fn nothing_is_presented_under_a_guard_held_for_too_long() {
    let world = World::new(Reuse::Revokes);
    world.disk.slow.store(91, Ordering::SeqCst);
    let error = world.process().access_token().await.unwrap_err();
    assert!(matches!(error, GrantError::Guard(_)), "{error:?}");
    assert_eq!(world.issuer.bytes(), 0);
    assert_eq!(world.disk.json().get("sending"), None);
}

/// A program that runs for a moment, on a runtime it drops.
#[test]
fn a_host_that_ends_waits_for_the_refresh_it_began() {
    let world = World::with_access(Reuse::Revokes);
    world.clock.pass(LIFE * 3 / 4);
    let grant = world.process();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        assert_eq!(given(grant.access_token().await), "at-1");
        grant.finish().await.unwrap();
    });
    drop(runtime);
    assert_eq!(world.disk.json()["refresh_token"], "rt-2");
    assert_eq!(world.issuer.requests(), 1);
}

#[tokio::test]
async fn the_scopes_of_a_refresh_reach_the_host() {
    let world = World::new(Reuse::NeverReplaced);
    let body = r#"{"access_token":"at-2","expires_in":3600,"scope":"mail contacts"}"#;
    world.issuer.next([Fault::Says("200 OK", "", body)]);
    given(world.process().access_token().await);
    let events = world.events();
    let AttemptResult::Refreshed {
        granted: Some(granted),
    } = &events[0].result
    else {
        panic!("{:?}", events[0].result);
    };
    assert!(granted.grants("mail") && granted.grants("contacts"));
    // One that names none says nothing has changed.
    world.clock.pass(120);
    let refused = Secret::new("at-2");
    given(world.process().access_token_refused(&refused).await);
    assert_eq!(
        world.events()[1].result,
        AttemptResult::Refreshed { granted: None }
    );
}
