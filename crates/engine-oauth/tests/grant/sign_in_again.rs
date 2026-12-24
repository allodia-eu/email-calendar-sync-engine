//! When a person is asked to sign in again, and everything that is not a reason to.

use engine_oauth::{GrantError, SignInReason, Standing};

use crate::{
    issuer::{Fault, REFUSAL, Reuse},
    support::{LIFE, T0, World, a_new_sign_in, given},
};

const HOUR: u64 = 3600;
const DAY: u64 = 24 * HOUR;

/// Presses on until the grant asks for a sign-in, and says after how long and why.
async fn asked_after(world: &World) -> (u64, SignInReason) {
    let grant = world.process();
    for _ in 0..2000 {
        match grant.access_token().await {
            Err(GrantError::Waiting { until }) => {
                let standing = grant.standing().await.unwrap();
                assert_eq!(standing, Standing::Waiting { next_try: until });
                world.clock.set(until.as_unix());
            }
            Err(GrantError::SignInAgain(reason)) => return (world.clock.unix() - T0, reason),
            other => panic!("{other:?}"),
        }
    }
    panic!("nobody was asked");
}

#[tokio::test]
async fn three_refusals_within_the_hour_ask_nobody() {
    let world = World::new(Reuse::Refuses);
    world.issuer.next([REFUSAL, REFUSAL, REFUSAL]);
    let grant = world.process();
    for after in [60, 660, 1260] {
        match grant.access_token().await {
            Err(GrantError::Waiting { until }) => {
                assert_eq!(until.as_unix(), T0 + after);
                world.clock.set(T0 + after);
            }
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(given(grant.access_token().await), "at-5");
    assert_eq!(world.disk.json().get("refusals"), None);
}

#[tokio::test]
async fn an_hour_of_refusals_asks_and_a_success_withdraws_it() {
    let world = World::new(Reuse::Refuses);
    world.issuer.next((0..8).map(|_| REFUSAL));
    let (after, reason) = asked_after(&world).await;
    assert_eq!(reason, SignInReason::Refused);
    // Looked at after a minute and then every ten, the eighth refusal is the first past the hour.
    assert_eq!(after, HOUR + 60);
    assert!(world.events().last().unwrap().asks_to_sign_in);

    // It is still tried, by the hour and at a start.
    let asked = world.issuer.requests();
    let grant = world.process();
    world.clock.pass(HOUR - 1);
    let error = grant.access_token().await.unwrap_err();
    assert!(matches!(error, GrantError::SignInAgain(_)), "{error:?}");
    assert_eq!(world.issuer.requests(), asked);
    assert_eq!(
        grant.standing().await.unwrap(),
        Standing::SignInAgain(SignInReason::Refused)
    );
    assert_eq!(given(grant.access_token_at_start().await), "at-10");
    assert_eq!(grant.standing().await.unwrap(), Standing::Working);
    assert_eq!(world.disk.json().get("notice"), None);
}

#[tokio::test]
async fn a_new_sign_in_answers_the_question() {
    let world = World::new(Reuse::Refuses);
    world.issuer.next((0..20).map(|_| REFUSAL));
    asked_after(&world).await;
    let grant = world.process();
    let tokens = a_new_sign_in(world.clock.unix()).await;
    grant.sign_in(&tokens, None).await.unwrap();
    assert_eq!(given(grant.access_token().await), "at-9");
    assert_eq!(grant.standing().await.unwrap(), Standing::Working);
}

#[tokio::test]
async fn nobody_is_asked_while_the_access_token_works() {
    let world = World::with_access(Reuse::Refuses);
    world.disk.edit("obtained_at", T0 - DAY);
    world.disk.edit("expires_at", T0 + 3 * HOUR);
    world.issuer.next((0..40).map(|_| REFUSAL));
    let grant = world.process();
    let mut refused = 0;
    while world.clock.unix() < T0 + 3 * HOUR {
        assert_eq!(given(grant.access_token().await), "at-1");
        // The attempt behind the caller's back ends before the clock moves on.
        crate::support::eventually(|| !world.guard.is_held() && world.events().len() > refused)
            .await;
        refused = world.events().len();
        assert_eq!(grant.standing().await.unwrap(), Standing::Working);
        world.clock.pass(600);
    }
    assert!(refused > 10);
    let error = grant.access_token().await.unwrap_err();
    assert!(matches!(error, GrantError::SignInAgain(_)), "{error:?}");
}

#[tokio::test]
async fn a_day_of_other_errors_is_told_in_the_issuers_words() {
    let world = World::new(Reuse::Refuses);
    let body = r#"{"error":"invalid_client","error_description":"This app was disabled."}"#;
    let says = Fault::Says("401 Unauthorized", "", body);
    world.issuer.next((0..200).map(|_| says.clone()));
    let (after, reason) = asked_after(&world).await;
    assert_eq!(after, DAY);
    let SignInReason::Failing(Some(error)) = reason else {
        panic!("{reason:?}");
    };
    assert_eq!(error.code(), "invalid_client");
    assert_eq!(error.description(), Some("This app was disabled."));
    // The next process knows that, and not the words.
    assert_eq!(
        world.process().standing().await.unwrap(),
        Standing::SignInAgain(SignInReason::Failing(None))
    );
}

#[tokio::test]
async fn an_issuer_is_left_alone_for_as_long_as_it_says_up_to_an_hour() {
    for (status, header, wait) in [
        ("429 Too Many Requests", "Retry-After: 120\r\n", 120),
        ("429 Too Many Requests", "Retry-After: 86400\r\n", HOUR),
        ("503 Service Unavailable", "Retry-After: 30\r\n", 30),
        ("429 Too Many Requests", "", 60),
    ] {
        let world = World::new(Reuse::Refuses);
        world.issuer.next([Fault::Says(status, header, "{}")]);
        let grant = world.process();
        for passes in [0, wait - 1] {
            world.clock.pass(passes);
            match grant.access_token_at_start().await {
                Err(GrantError::Waiting { until }) => assert_eq!(until.as_unix(), T0 + wait),
                other => panic!("{status} {header}: {other:?}"),
            }
        }
        assert_eq!(world.issuer.requests(), 1);
        world.clock.pass(1);
        assert_eq!(given(grant.access_token().await), "at-3");
    }
}

#[tokio::test]
async fn a_clock_set_back_neither_stretches_a_wait_nor_loops() {
    let world = World::new(Reuse::Refuses);
    world.issuer.next((0..5).map(|_| REFUSAL));
    let grant = world.process();
    assert!(grant.access_token().await.is_err());
    for (requests, back) in [(2, HOUR), (3, DAY), (4, 400 * DAY)] {
        world.clock.set(T0 - back);
        for _ in 0..3 {
            match grant.access_token().await {
                Err(GrantError::Waiting { until }) => {
                    assert_eq!(until.as_unix(), T0 - back + 600);
                }
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(world.issuer.requests(), requests);
    }
}

#[tokio::test]
async fn a_token_dated_by_a_clock_that_ran_ahead_is_replaced() {
    let world = World::with_access(Reuse::Refuses);
    world.clock.set(T0 - LIFE);
    assert_eq!(given(world.process().access_token().await), "at-2");
}
