//! Every way an issuer treats a refresh token it has replaced, against every way an answer fails
//! to arrive.

use engine_oauth::{AttemptResult, GrantError, SignInReason, Standing};
use engine_provider::Secret;
use serde_json::json;

use crate::{
    issuer::{Fault, Reuse},
    support::{T0, World, given},
};

const ALL: [Reuse; 5] = [
    Reuse::NeverReplaced,
    Reuse::SameSuccessor,
    Reuse::NewSuccessor,
    Reuse::Refuses,
    Reuse::Revokes,
];

fn forgives(reuse: Reuse) -> bool {
    !matches!(reuse, Reuse::Refuses | Reuse::Revokes)
}

/// Asks for a token whenever the library says to come back, until one comes (`true`) or the person
/// is asked to sign in (`false`).
async fn ends_working(world: &World) -> bool {
    let grant = world.process();
    for _ in 0..40 {
        match grant.access_token().await {
            Ok(_) => return true,
            Err(GrantError::Waiting { until }) => world.clock.set(until.as_unix()),
            Err(GrantError::SignInAgain(reason)) => {
                assert_eq!(reason, SignInReason::Refused);
                assert!(world.clock.unix() >= T0 + 3600, "asked too early");
                return false;
            }
            Err(error) => panic!("{error:?}"),
        }
    }
    panic!("neither a token nor a question");
}

#[tokio::test]
async fn a_request_that_got_no_answer_is_repeated_at_once() {
    for reuse in ALL {
        let world = World::new(reuse);
        world.issuer.next([Fault::Lost]);
        let grant = world.process();
        assert_eq!(given(grant.access_token().await), "at-3", "{reuse:?}");
        assert_eq!(world.issuer.presented(), ["rt-1", "rt-1"]);
        let events = world.events();
        assert!(matches!(events[0].result, AttemptResult::NoAnswer(_)));
        assert_eq!(events[1].unanswered_before, 1);
        assert_eq!(events[1].result, AttemptResult::Refreshed { granted: None });

        // A stray copy of the first may still arrive, so nobody refreshes yet.
        let refused = grant.access_token_refused(&Secret::new("at-3")).await;
        match refused {
            Err(GrantError::Waiting { until }) => assert_eq!(until.as_unix(), T0 + 120),
            other => panic!("{reuse:?}: {other:?}"),
        }
    }
}

/// The process that sent it is gone; the record tells the next one.
#[tokio::test]
async fn a_process_that_finds_an_unanswered_request_repeats_it_at_once() {
    for reuse in ALL {
        let world = World::new(reuse);
        world.disk.edit("sending", json!({"tries": 1, "last": T0}));
        world.clock.pass(3);
        assert_eq!(given(world.process().access_token().await), "at-2");
        assert_eq!(world.events()[0].unanswered_before, 1);
        assert_eq!(world.disk.json().get("sending"), None);
    }
}

#[tokio::test]
async fn after_two_requests_without_an_answer_the_wait_begins() {
    let world = World::new(Reuse::SameSuccessor);
    world.issuer.next([Fault::Lost, Fault::Lost]);
    let grant = world.process();
    for _ in 0..3 {
        match grant.access_token().await {
            Err(GrantError::Waiting { until }) => assert_eq!(until.as_unix(), T0 + 5),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(world.issuer.requests(), 2);
    assert_eq!(
        grant.standing().await.unwrap(),
        Standing::Waiting {
            next_try: engine_oauth::Timestamp::from_unix(T0 + 5)
        }
    );
}

/// The refresh token of a broken answer is the only one that is still good.
#[tokio::test]
async fn an_answer_cut_short_still_gives_its_refresh_token() {
    for reuse in ALL {
        let world = World::new(reuse);
        world.issuer.next([Fault::Cut]);
        let grant = world.process();
        match grant.access_token().await {
            Err(GrantError::Waiting { until }) => assert_eq!(until.as_unix(), T0 + 5),
            other => panic!("{reuse:?}: {other:?}"),
        }
        world.clock.pass(5);
        assert_eq!(given(grant.access_token().await), "at-3", "{reuse:?}");
        assert_eq!(world.disk.json().get("sending"), None);
    }
}

/// Up to three faults in every order. Only an issuer that never forgives a repeat, and has
/// processed a request whose answer was lost, costs a sign-in.
#[tokio::test]
async fn whatever_goes_wrong_a_grant_ends_working_or_was_already_lost() {
    let faults = [
        Fault::Lost,
        Fault::AnswerLost,
        Fault::Unreadable,
        Fault::Cut,
    ];
    let orders = faults.iter().flat_map(|first| {
        let faults = &faults;
        faults.iter().flat_map(move |second| {
            faults
                .iter()
                .map(move |third| [first.clone(), second.clone(), third.clone()])
        })
    });
    for order in orders {
        for reuse in ALL {
            let world = World::new(reuse);
            world.issuer.next(order.clone());
            let spent = order
                .iter()
                .any(|fault| matches!(fault, Fault::AnswerLost | Fault::Unreadable));
            let works = ends_working(&world).await;
            assert_eq!(works, forgives(reuse) || !spent, "{reuse:?}: {order:?}");
        }
    }
}
