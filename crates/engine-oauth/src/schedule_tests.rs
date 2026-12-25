//! The refresh schedule: every wait, every way to being asked, and what a changed clock does.

use super::*;

const HOURS: u64 = 3600;
const DAY: u64 = 24 * HOURS;
/// Any moment; the tests count from it.
const T0: u64 = 1_800_000_000;

fn t(after: u64) -> Timestamp {
    Timestamp::from_unix(T0 + after)
}

/// An access token issued at `at` that lives an hour.
fn access(at: u64) -> Access {
    Access {
        obtained_at: t(at),
        expires_at: t(at + HOURS),
        refused: false,
    }
}

/// A grant refreshed at `at`.
fn fresh(at: u64) -> State {
    State {
        access: Some(access(at)),
        ..State::default()
    }
}

/// `state` after a request sent and answered at `at`.
fn asked(state: State, at: u64, outcome: Outcome) -> State {
    state.presenting(t(at)).answered(t(at), outcome)
}

/// How long after `at` the next refresh is due.
fn wait(state: &State, at: u64) -> u64 {
    state.due(t(at)).since(t(at)).unwrap().as_secs()
}

#[test]
fn a_grant_in_good_order_is_refreshed_in_the_last_quarter_of_its_tokens_life() {
    let state = fresh(0);
    assert_eq!(wait(&state, 0), 2700);
    assert_eq!(wait(&state, 2699), 1);
    assert_eq!(wait(&state, 2700), 0);
    assert!(state.access_works(t(3599)));
    assert!(!state.access_works(t(3600)));
    assert_eq!(wait(&State::default(), 0), 0, "nothing but a refresh token");
}

#[test]
fn the_waits_after_no_answer_start_at_once_and_end_at_a_quarter_of_an_hour() {
    let mut state = State::default();
    let mut waits = Vec::new();
    let mut now = 0;
    for _ in 0..8 {
        state = state.presenting(t(now));
        waits.push(wait(&state, now));
        now += waits.last().unwrap();
    }
    assert_eq!(waits, [0, 5, 15, 30, 60, 300, 900, 900]);
    assert!(!state.notice, "silence is never a refusal");
}

#[test]
fn a_refused_grant_is_looked_at_after_a_minute_and_then_every_ten() {
    let mut state = State::default();
    let mut waits = Vec::new();
    let mut now = 0;
    for _ in 0..4 {
        state = asked(state, now, Outcome::Refused);
        waits.push(wait(&state, now));
        now += waits.last().unwrap();
    }
    assert_eq!(waits, [60, 600, 600, 600]);
}

/// The refusal may be the issuer's answer to a repeat, whose window to forgive it is short.
#[test]
fn a_refusal_after_an_unanswered_request_stays_on_the_faster_schedule() {
    let state = State::default().presenting(t(0));
    let state = asked(state, 0, Outcome::Refused);
    assert_eq!(wait(&state, 0), 5);
    let state = asked(state, 5, Outcome::Refused);
    assert_eq!(wait(&state, 5), 15);
    assert_eq!(state.refusals.unwrap().count, 2);
}

#[test]
fn it_takes_three_refusals_the_last_an_hour_after_the_first() {
    for (minutes, asks) in [
        (&[0][..], false),
        (&[0, 60], false),
        (&[0, 1, 11], false),
        (&[0, 1, 11, 21, 31, 41, 51], false),
        (&[0, 1, 59], false),
        (&[0, 1, 60], true),
        (&[0, 90, 91], true),
    ] {
        let state = minutes.iter().fold(State::default(), |state, minute| {
            asked(state, minute * 60, Outcome::Refused)
        });
        assert_eq!(state.notice, asks, "{minutes:?}");
    }
}

#[test]
fn nobody_is_asked_while_the_access_token_works() {
    let mut state = fresh(0);
    state.access.as_mut().unwrap().expires_at = t(2 * HOURS);
    for at in [0, 60, HOURS] {
        state = asked(state, at, Outcome::Refused);
        assert!(!state.notice, "{at}");
    }
    assert!(state.refused_for_good());
    let state = asked(state, 2 * HOURS, Outcome::Refused);
    assert!(state.notice, "the token has expired since");
}

/// What a person is asked after an hour of refusals, and the state it leaves.
fn asking() -> (State, u64) {
    let state = [0, 60, HOURS].iter().fold(State::default(), |state, at| {
        asked(state, *at, Outcome::Refused)
    });
    assert!(state.notice);
    (state, HOURS)
}

#[test]
fn a_person_being_asked_does_not_stop_the_grant_being_tried_every_hour() {
    let (state, now) = asking();
    assert_eq!(wait(&state, now), HOURS);
    let state = asked(state, now + HOURS, Outcome::Refused);
    assert_eq!(wait(&state, now + HOURS), HOURS);
    // No answer, and an issuer's other errors, keep the hour too.
    let unanswered = state.presenting(t(now + 2 * HOURS));
    assert_eq!(wait(&unanswered, now + 2 * HOURS), HOURS);
    let declined = asked(state, now + 2 * HOURS, Outcome::Declined);
    assert_eq!(wait(&declined, now + 2 * HOURS), 600);
    assert_eq!(wait(&declined, now + 2 * HOURS + 600), HOURS);
}

#[test]
fn a_success_withdraws_the_question_and_every_count() {
    let (state, now) = asking();
    let state = asked(state, now, Outcome::Granted(Some(access(now))));
    assert_eq!(state, fresh(now));
}

#[test]
fn a_start_tries_at_once_for_a_person_being_asked_unless_the_issuer_said_to_wait() {
    let (state, now) = asking();
    assert!(state.may_try_at_start(t(now + 1)));
    let throttled = asked(state, now + 1, Outcome::Throttled(Some(seconds(300))));
    assert!(!throttled.may_try_at_start(t(now + 2)));
    assert!(throttled.may_try_at_start(t(now + 302)));
    let refused = asked(State::default(), 0, Outcome::Refused);
    assert!(!refused.may_try_at_start(t(1)), "nobody is being asked");
}

#[test]
fn after_a_recovery_nobody_refreshes_for_two_minutes() {
    let state = State::default().presenting(t(0));
    let recovered = asked(state, 5, Outcome::Granted(None));
    assert_eq!(wait(&recovered, 5), 120);
    // An answer to the only request sent leaves nothing stray, and nothing to wait out.
    let plain = asked(State::default(), 5, Outcome::Granted(Some(access(5))));
    assert_eq!(plain.recovered_at, None);
}

#[test]
fn a_refused_access_token_is_replaced_at_once_unless_it_is_new() {
    let mut state = fresh(0);
    state.access.as_mut().unwrap().refused = true;
    assert!(!state.access_works(t(1)));
    assert_eq!(wait(&state, 30), 90);
    assert_eq!(wait(&state, 120), 0);
    // The next one is refused as well: that is no loop.
    let mut state = asked(state, 120, Outcome::Granted(Some(access(120))));
    state.access.as_mut().unwrap().refused = true;
    assert_eq!(wait(&state, 121), 119);
}

#[test]
fn an_issuers_wait_is_kept_up_to_an_hour() {
    for (asks, kept) in [
        (None, 60),
        (Some(0), 1),
        (Some(40), 40),
        (Some(3600), 3600),
        (Some(90_000), 3600),
    ] {
        let state = asked(fresh(0), 3000, Outcome::Throttled(asks.map(seconds)));
        assert_eq!(wait(&state, 3000), kept, "{asks:?}");
        assert_eq!(wait(&state, 3000 + kept), 0, "{asks:?}");
        assert!(state.refusals.is_none() && state.failing_since.is_none());
    }
}

#[test]
fn other_errors_are_never_refusals_and_a_day_of_them_is_told() {
    for (outcome, every) in [(Outcome::Temporary, 60), (Outcome::Declined, 600)] {
        let mut state = State::default();
        let mut now = 0;
        while now < DAY {
            state = asked(state, now, outcome);
            assert!(!state.notice, "{outcome:?} at {now}");
            assert_eq!(wait(&state, now), every, "{outcome:?}");
            now += every;
        }
        state = asked(state, now, outcome);
        assert!(state.notice, "{outcome:?}");
        assert!(state.refusals.is_none() && !state.refused_for_good());
    }
}

#[test]
fn a_day_of_errors_asks_nobody_while_the_access_token_works() {
    let mut state = fresh(0);
    state.access.as_mut().unwrap().expires_at = t(3 * DAY);
    let state = asked(state, 0, Outcome::Declined);
    let state = asked(state, 2 * DAY, Outcome::Declined);
    assert!(!state.notice);
    assert!(asked(state, 3 * DAY, Outcome::Declined).notice);
}

/// The issuer answered, so nothing is unanswered; only an earlier silence stays one.
#[test]
fn an_answer_of_any_kind_ends_the_wait_for_one() {
    for outcome in [
        Outcome::Refused,
        Outcome::Throttled(None),
        Outcome::Temporary,
        Outcome::Declined,
    ] {
        assert!(asked(fresh(0), 0, outcome).sending.is_none(), "{outcome:?}");
        let earlier = fresh(0).presenting(t(0));
        assert!(asked(earlier, 1, outcome).sending.is_some(), "{outcome:?}");
    }
}

#[test]
fn a_clock_set_back_never_stretches_a_wait() {
    let refused = asked(State::default(), 0, Outcome::Refused);
    let recovered = asked(
        State::default().presenting(t(0)),
        0,
        Outcome::Granted(Some(access(0))),
    );
    let states = [
        State::default().presenting(t(0)).presenting(t(0)),
        refused,
        asked(refused, 0, Outcome::Refused),
        recovered,
        fresh(0),
        asking().0,
        asked(fresh(0), 0, Outcome::Throttled(Some(seconds(3600)))),
    ];
    for back in [HOURS + 1, DAY, 400 * DAY] {
        let now = Timestamp::from_unix(T0 - back);
        for state in states {
            assert_eq!(state.due(now), now, "{back} s back: {state:?}");
        }
    }
    // A small step back can only bring a try forward, but never loops: the next one is dated anew.
    let state = states[2].presenting(Timestamp::from_unix(T0 - 60));
    let state = state.answered(Timestamp::from_unix(T0 - 60), Outcome::Refused);
    assert_eq!(state.due(Timestamp::from_unix(T0 - 60)).as_unix(), T0 + 540);
}

#[test]
fn an_access_token_from_the_future_is_not_presented() {
    let state = fresh(0);
    let now = Timestamp::from_unix(T0 - DAY);
    assert!(!state.access_works(now));
    assert_eq!(state.due(now), now);
}

/// Refusals dated by a clock that ran ahead keep their count, and their hour starts again.
#[test]
fn times_dated_ahead_of_the_clock_do_not_ask_early() {
    let ahead = asked(State::default(), DAY, Outcome::Refused);
    let state = asked(ahead, DAY + 60, Outcome::Refused);
    let state = asked(state, 0, Outcome::Refused);
    assert_eq!(state.refusals.unwrap().count, 3);
    assert!(!state.notice);
    assert!(!asked(state, HOURS - 1, Outcome::Refused).notice);
    assert!(asked(state, HOURS, Outcome::Refused).notice);

    let run = asked(State::default(), 2 * DAY, Outcome::Declined);
    let run = asked(run, 0, Outcome::Declined);
    assert_eq!(run.failing_since, Some(t(0)));
    // Put forward a day, two refusals are still two.
    let one = asked(State::default(), 0, Outcome::Refused);
    assert!(!asked(one, DAY, Outcome::Refused).notice);
}

/// The hour is read off the clock, so one put forward between refusals shortens it. The person is
/// asked early, the grant is still tried, and a success takes the question back.
#[test]
fn a_clock_put_forward_after_two_refusals_asks_at_the_third() {
    let two = asked(
        asked(State::default(), 0, Outcome::Refused),
        60,
        Outcome::Refused,
    );
    let asking = asked(two, DAY, Outcome::Refused);
    assert!(asking.notice);
    assert!(asking.may_try_at_start(t(DAY + 1)));
    let state = asked(asking, DAY + HOURS, Outcome::Granted(None));
    assert!(!state.notice);
}

#[test]
fn a_count_from_another_week_is_forgotten() {
    let two = [0, 60].iter().fold(State::default(), |state, at| {
        asked(state, *at, Outcome::Refused)
    });
    let later = 7 * DAY + 61;
    assert_eq!(wait(&two, later), 0);
    let state = asked(two, later, Outcome::Refused);
    assert_eq!(state.refusals.unwrap().count, 1);
    assert!(!state.notice);

    let run = asked(State::default(), 0, Outcome::Declined);
    let state = asked(run, 7 * DAY + 1, Outcome::Declined);
    assert_eq!(state.failing_since, Some(t(7 * DAY + 1)));
    assert!(!state.notice);
}

#[test]
fn a_refusal_ends_a_run_of_other_errors() {
    let state = asked(State::default(), 0, Outcome::Declined);
    let state = asked(state, DAY, Outcome::Refused);
    assert_eq!(state.failing_since, None);
    assert!(!asked(state, DAY + 600, Outcome::Declined).notice);
}

/// Every order of answers, to a depth that passes each branch: no state is ever retried without a
/// pause beyond the one repeat after silence, and none is parked past an hour.
#[test]
fn no_order_of_answers_loops_or_parks_a_grant() {
    let events = [
        None,
        Some(Outcome::Refused),
        Some(Outcome::Throttled(None)),
        Some(Outcome::Throttled(Some(seconds(9999)))),
        Some(Outcome::Temporary),
        Some(Outcome::Declined),
        Some(Outcome::Granted(None)),
    ];
    let mut reached = vec![(State::default(), 0, 0)];
    for _ in 0..6 {
        let mut next = Vec::new();
        for (state, now, repeats) in reached {
            for event in events {
                let sent = state.presenting(t(now));
                let after = event.map_or(sent, |outcome| sent.answered(t(now), outcome));
                let pause = wait(&after, now);
                let repeats = if pause == 0 { repeats + 1 } else { 0 };
                assert!(repeats <= 1, "{after:?}");
                assert!(pause <= HOURS, "{after:?}");
                next.push((after, now + pause, repeats));
            }
        }
        reached = next;
    }
}
