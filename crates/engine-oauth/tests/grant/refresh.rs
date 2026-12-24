//! When a refresh happens, and what is on disk around it.

use std::sync::atomic::Ordering;

use engine_oauth::{AttemptResult, GrantError, GrantRecord, RecordError, Standing, TokenEndpoint};
use engine_provider::Secret;
use serde_json::json;

use crate::{
    issuer::Reuse,
    support::{LIFE, T0, World, a_new_sign_in, eventually, given},
};

#[tokio::test]
async fn a_refresh_stores_what_it_got_before_anyone_has_it() {
    let world = World::new(Reuse::Refuses);
    let token = world.process().access_token().await.unwrap();
    assert_eq!(token.secret().expose(), "at-2");
    assert_eq!(token.expires_at().as_unix(), T0 + LIFE);
    assert_eq!(
        world.disk.json(),
        json!({
            "v": 1, "generation": 1, "refresh_token": "rt-2", "access_token": "at-2",
            "obtained_at": T0, "expires_at": T0 + LIFE, "host_data": "the host's own",
        })
    );
    assert_eq!(world.awake.ever.load(Ordering::SeqCst), 1);
    assert_eq!(world.awake.now.load(Ordering::SeqCst), 0);
    assert!(!world.guard.is_held());
    let events = world.events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].result, AttemptResult::Refreshed);
    assert_eq!(events[0].unanswered_before, 0);
    assert_eq!(events[0].grant.as_str(), "alice@test.local");
    assert!(!format!("{:?}", events[0]).contains("alice"));
}

#[tokio::test]
async fn a_start_uses_the_stored_token() {
    let world = World::with_access(Reuse::Refuses);
    world.clock.pass(LIFE * 3 / 4 - 1);
    assert_eq!(given(world.process().access_token_at_start().await), "at-1");
    assert_eq!(world.process().standing().await.unwrap(), Standing::Working);
    assert_eq!(world.issuer.requests(), 0);
}

#[tokio::test]
async fn in_its_last_quarter_a_token_is_replaced_behind_the_callers_back() {
    let world = World::with_access(Reuse::Refuses);
    world.clock.pass(LIFE * 3 / 4);
    world.issuer.hold();
    let grant = world.process();
    assert_eq!(given(grant.access_token().await), "at-1");
    world.issuer.has_received(1).await;
    assert_eq!(given(grant.access_token().await), "at-1");
    world.issuer.release();
    eventually(|| world.disk.json()["access_token"] == "at-2").await;
    assert_eq!(given(grant.access_token().await), "at-2");
    assert_eq!(world.issuer.requests(), 1);
}

#[tokio::test]
async fn a_token_about_to_expire_is_waited_past_and_used_if_nothing_better_comes() {
    let world = World::with_access(Reuse::Refuses);
    world.clock.pass(LIFE - 60);
    assert_eq!(given(world.process().access_token().await), "at-2");

    let world = World::with_access(Reuse::Refuses);
    world.clock.pass(LIFE - 60);
    let nobody = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = nobody.local_addr().unwrap();
    drop(nobody);
    let nowhere = TokenEndpoint::new(&format!("http://{address}/token"), "client-1").unwrap();
    let grant = world.process_at(nowhere);
    assert_eq!(given(grant.access_token().await), "at-1");
    world.clock.pass(60);
    let error = grant.access_token().await.unwrap_err();
    assert!(matches!(error, GrantError::Unreachable(_)), "{error:?}");
}

/// Nothing was presented, so nothing is uncertain, and the next network is tried soon.
#[tokio::test]
async fn an_issuer_that_cannot_be_reached_leaves_no_trace() {
    let world = World::new(Reuse::Refuses);
    let before = world.disk.json();
    let nobody = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = nobody.local_addr().unwrap();
    drop(nobody);
    let nowhere = TokenEndpoint::new(&format!("http://{address}/token"), "client-1").unwrap();
    let grant = world.process_at(nowhere);
    for (passes, dialled) in [(0, 1), (9, 1), (1, 2)] {
        world.clock.pass(passes);
        let error = grant.access_token().await.unwrap_err();
        assert!(matches!(error, GrantError::Unreachable(_)), "{error:?}");
        assert_eq!(world.events().len(), dialled);
    }
    assert_eq!(world.disk.json(), before);
}

#[tokio::test]
async fn the_record_says_a_token_is_going_out_before_it_does() {
    let world = World::new(Reuse::Refuses);
    world.issuer.hold();
    let grant = world.process();
    let asking = tokio::spawn(async move { grant.access_token().await });
    world.issuer.has_received(1).await;
    assert_eq!(
        world.disk.json()["sending"],
        json!({"tries": 1, "last": T0})
    );
    assert!(world.guard.is_held());
    assert_eq!(world.awake.now.load(Ordering::SeqCst), 1);
    world.issuer.release();
    assert_eq!(given(asking.await.unwrap()), "at-2");
}

#[tokio::test]
async fn nothing_is_sent_that_could_not_be_written_down_first() {
    let world = World::new(Reuse::Refuses);
    world.disk.fail_a_write_after(0);
    let grant = world.process();
    let error = grant.access_token().await.unwrap_err();
    assert!(matches!(error, GrantError::Store(_)), "{error:?}");
    assert_eq!(world.issuer.bytes(), 0);
    // The next connection is answered after the last was read to its end.
    assert_eq!(given(grant.access_token().await), "at-2");
    assert_eq!(world.issuer.presented(), ["rt-1"]);
}

/// The successor of a spent refresh token exists once. It is not lost to a full disk, and nobody
/// has the access token until it is safe.
#[tokio::test]
async fn an_answer_the_store_does_not_take_is_stored_first_thing_next_time() {
    let world = World::new(Reuse::Revokes);
    // Three earlier requests went unanswered, so the next one after this would be a while.
    world
        .disk
        .edit("sending", json!({"tries": 3, "last": T0 - 60}));
    world.disk.fail_a_write_after(1);
    let grant = world.process();
    let error = grant.access_token().await.unwrap_err();
    assert!(matches!(error, GrantError::Store(_)), "{error:?}");
    assert_eq!(world.disk.json()["refresh_token"], "rt-1");
    assert_eq!(given(grant.access_token().await), "at-2");
    assert_eq!(world.disk.json()["refresh_token"], "rt-2");
    assert_eq!(world.issuer.requests(), 1);
}

#[tokio::test]
async fn a_store_that_cannot_be_read_is_not_a_signed_out_person() {
    let world = World::with_access(Reuse::Refuses);
    world.disk.reads_fail.store(true, Ordering::SeqCst);
    let grant = world.process();
    let error = grant.access_token().await.unwrap_err();
    assert!(matches!(error, GrantError::Store(_)), "{error:?}");
    let error = grant.standing().await.unwrap_err();
    assert!(error.to_string().contains("keychain is locked"), "{error}");
}

#[tokio::test]
async fn a_record_of_a_newer_release_is_left_alone() {
    let world = World::new(Reuse::Refuses);
    world
        .disk
        .put(r#"{"v":2,"generation":1,"refresh_token":"rt-1"}"#);
    let grant = world.process();
    let newer = |error| matches!(error, GrantError::Record(RecordError::Newer));
    assert!(newer(grant.access_token().await.unwrap_err()));
    assert_eq!(grant.standing().await.unwrap(), Standing::StoredByNewer);
    let tokens = a_new_sign_in(T0).await;
    assert!(newer(grant.sign_in(&tokens, None).await.unwrap_err()));
    let changed = grant.update_host_data(|_| None).await;
    assert!(newer(changed.unwrap_err()));
    assert_eq!(world.disk.json()["v"], 2);
    assert_eq!(world.issuer.requests(), 0);
}

#[tokio::test]
async fn a_record_that_cannot_be_read_waits_for_a_new_sign_in() {
    let world = World::new(Reuse::Refuses);
    world.disk.put("{");
    let grant = world.process();
    let error = grant.access_token().await.unwrap_err();
    assert!(
        matches!(error, GrantError::Record(RecordError::Unreadable)),
        "{error:?}"
    );
    assert_eq!(grant.standing().await.unwrap(), Standing::Unreadable);
    let tokens = a_new_sign_in(T0).await;
    grant.sign_in(&tokens, Some("new")).await.unwrap();
    assert_eq!(world.disk.json()["generation"], 1);
    assert_eq!(given(grant.access_token().await), "at-9");
}

#[tokio::test]
async fn a_credential_that_is_no_grant_is_never_refreshed() {
    let world = World::new(Reuse::Refuses);
    world
        .disk
        .put(GrantRecord::new(None, Some("a password")).to_bytes());
    let grant = world.process();
    let error = grant.access_token().await.unwrap_err();
    assert!(matches!(error, GrantError::NotRenewable), "{error:?}");
    assert_eq!(grant.standing().await.unwrap(), Standing::NotRenewable);
    let refused = grant.access_token_refused(&Secret::new("at-1")).await;
    assert!(matches!(refused, Err(GrantError::NotRenewable)));
    assert_eq!(world.issuer.requests(), 0);
}
