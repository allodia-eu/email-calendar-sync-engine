//! What a sign-out, a new sign-in, a caller that leaves and a panic do to a refresh under way.

use std::sync::Arc;

use engine_http::test_server::user_agent;
use engine_oauth::{
    AddressPolicy, Grant, GrantError, GrantId, Ports, RefreshEvent, RefreshObserver, Standing,
    TokenClient,
};
use engine_tls::TlsClientConfig;

use crate::{
    issuer::Reuse,
    support::{T0, World, a_new_sign_in, eventually, given, the_tokens_of},
};

#[tokio::test]
async fn after_a_sign_out_no_token_comes_from_a_refresh_under_way() {
    let world = World::new(Reuse::Refuses);
    world.issuer.hold();
    let grant = world.process();
    let asking = tokio::spawn({
        let grant = grant.clone();
        async move { grant.access_token().await }
    });
    world.issuer.has_received(1).await;
    grant.sign_out().await.unwrap();
    world.issuer.release();
    let error = asking.await.unwrap().unwrap_err();
    assert!(matches!(error, GrantError::SignedOut), "{error:?}");
    assert!(world.disk.is_empty());
    assert_eq!(grant.standing().await.unwrap(), Standing::SignedOut);
    grant
        .sign_out()
        .await
        .expect("signing out twice is no error");
    let changed = grant.update_host_data(|_| Some("back".to_owned())).await;
    assert!(matches!(changed, Err(GrantError::SignedOut)));
    assert!(world.disk.is_empty());
}

#[tokio::test]
async fn a_new_sign_in_wins_over_a_refresh_of_the_last() {
    let world = World::new(Reuse::Refuses);
    world.issuer.hold();
    let grant = world.process();
    let asking = tokio::spawn({
        let grant = grant.clone();
        async move { grant.access_token().await }
    });
    world.issuer.has_received(1).await;
    let tokens = a_new_sign_in(T0).await;
    grant.sign_in(&tokens, None).await.unwrap();
    world.issuer.release();
    assert_eq!(given(asking.await.unwrap()), "at-9");
    let record = world.disk.json();
    assert_eq!(record["generation"], 2);
    assert_eq!(record["refresh_token"], "rt-9");
    assert_eq!(record["host_data"], "the host's own");
    assert_eq!(record.get("sending"), None);
}

/// Nobody can say here whether the same person signed in, so their refresh token is neither lost
/// nor joined to another's access token.
#[tokio::test]
async fn a_new_sign_in_without_a_refresh_token_does_not_replace_one() {
    let world = World::new(Reuse::Refuses);
    let before = world.disk.json();
    let grant = world.process();
    let body = r#"{"access_token":"at-9","expires_in":3600}"#;
    let tokens = the_tokens_of(body, T0).await;
    let refused = grant.sign_in(&tokens, Some("new")).await;
    assert!(matches!(refused, Err(GrantError::NoRefreshToken)));
    assert_eq!(world.disk.json(), before);

    grant.sign_out().await.unwrap();
    grant.sign_in(&tokens, Some("new")).await.unwrap();
    assert_eq!(given(grant.access_token().await), "at-9");
    grant.sign_in(&tokens, None).await.expect("nothing to lose");
}

#[tokio::test]
async fn the_hosts_document_changes_during_a_refresh_and_stays_changed() {
    let world = World::new(Reuse::Refuses);
    world.issuer.hold();
    let grant = world.process();
    let asking = tokio::spawn({
        let grant = grant.clone();
        async move { grant.access_token().await }
    });
    world.issuer.has_received(1).await;
    grant
        .update_host_data(|stored| stored.map(|stored| format!("{stored}, changed")))
        .await
        .unwrap();
    assert_eq!(world.disk.json()["sending"]["tries"], 1);
    world.issuer.release();
    assert_eq!(given(asking.await.unwrap()), "at-2");
    assert_eq!(world.disk.json()["host_data"], "the host's own, changed");
}

#[tokio::test]
async fn a_caller_that_stops_waiting_does_not_take_the_answer_with_it() {
    let world = World::new(Reuse::Revokes);
    world.issuer.hold();
    let grant = world.process();
    let asking = tokio::spawn({
        let grant = grant.clone();
        async move { grant.access_token().await }
    });
    world.issuer.has_received(1).await;
    asking.abort();
    assert!(asking.await.unwrap_err().is_cancelled());
    world.issuer.release();
    eventually(|| world.disk.json()["refresh_token"] == "rt-2").await;
    assert_eq!(given(grant.access_token().await), "at-2");
}

#[derive(Debug)]
struct Panics;

impl RefreshObserver for Panics {
    fn observed(&self, _: &RefreshEvent) {
        panic!("a host's own fault");
    }
}

#[tokio::test]
async fn a_panic_in_a_port_ends_one_attempt_and_not_the_grant() {
    let world = World::new(Reuse::Revokes);
    let ports = Ports::new(world.disk.clone(), world.guard.clone())
        .with_clock(world.clock.clone())
        .with_observer(Arc::new(Panics));
    let client = TokenClient::new(TlsClientConfig::bundled(), user_agent(), AddressPolicy::Any);
    let id = GrantId::new("bob@test.local");
    let grant = Grant::new(id, world.issuer.endpoint(), client, ports);
    let error = grant.access_token().await.unwrap_err();
    assert!(matches!(error, GrantError::Interrupted), "{error:?}");
    assert!(!world.guard.is_held());
    assert_eq!(given(grant.access_token().await), "at-2");
    assert!(!format!("{grant:?}").contains("bob"));
}
