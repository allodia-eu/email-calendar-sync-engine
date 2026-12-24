//! A list read from a store and the servers together, where the store holds a mailbox back to a
//! date and not every server goes on from there.

use engine_core::error::FailureClass;

use super::{
    Answer, World, changes, check, rows, walk,
    world::{first, inboxes, mailboxes_of_a, source},
};
use crate::{AnsweredBy, MailListQuery, Onward, PageRequest, Rest, SourceCoverage, Unavailable};

/// Runs the cases of a list read from a store and the servers together. `answer` reads a copy
/// ([`World::held`]) and the servers of the accounts that have one ([`World::serves`]), which fail
/// as [`World::failure`] says and read no more than **three** messages of one second, by a limit of
/// their own. Returns how many cases there were.
///
/// # Panics
///
/// When `answer` does not answer as the rule says.
pub async fn run_store_and_servers<F>(answer: F) -> usize
where
    F: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    a_second_too_full_for_one_server_hides_no_other_mailbox(&answer).await;
    mail_on_the_device_comes_between_a_servers(&answer).await;
    a_list_that_is_complete_says_so(&answer).await;
    a_server_that_is_away_is_waited_for(&answer).await;
    a_server_that_will_not_answer_by_itself_is_not(&answer).await;
    a_server_that_fails_after_it_was_passed_is_not_waited_for(&answer).await;
    a_mailbox_nobody_has_yet(&answer).await;
    one_message_in_two_mailboxes_held_to_different_depths(&answer).await;
    a_full_second_at_the_very_end_of_the_copy(&answer).await;
    changes::a_copy_goes_deeper_after_it_was_passed(&answer).await;
    changes::an_account_is_served_only_after_it_was_passed(&answer).await;
    changes::a_mailbox_goes_deeper_beside_another_of_its_account(&answer).await;
    changes::a_full_second_at_an_end_that_was_passed(&answer).await;
    changes::a_copy_is_pruned_below_where_the_list_is(&answer).await;
    14
}

pub(super) fn ends_at(day: &str, reached: bool, rest: Rest) -> SourceCoverage {
    SourceCoverage::EndsAt {
        since: format!("{day}T00:00:00Z").parse().expect("an instant"),
        reached,
        rest,
    }
}

fn failed(class: FailureClass) -> Rest {
    Rest::Failed {
        class,
        retry_after: None,
    }
}

pub(super) const CROWD: [&str; 5] = ["t2", "t5", "t1", "t4", "t3"];

/// Both are read on past the date they are held to. One comes to a second its server does not give
/// whole, and the other goes on to its beginning, years back.
async fn a_second_too_full_for_one_server_hides_no_other_mailbox<F>(answer: &F)
where
    F: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let query = inboxes(&["a", "b"]);
    let world = World::default()
        .with("a", &CROWD.map(|key| (key, "2026-03-10T09:00:00Z")))
        .with(
            "a",
            &[
                ("a-old", "2026-03-08T09:00:00Z"),
                ("a-new", "2026-03-12T09:00:00Z"),
            ],
        )
        .with(
            "b",
            &[
                ("b-far", "2010-05-01T09:00:00Z"),
                ("b-in", "2026-03-10T09:00:00Z"),
                ("b-new", "2026-03-11T09:00:00Z"),
                ("b-below", "2026-03-09T09:00:00Z"),
                ("b-above", "2026-03-10T09:00:01Z"),
            ],
        )
        .held_since("a", "2026-03-11", &[])
        .held_since("b", "2026-03-11", &[]);
    let last = walk(
        answer,
        &world,
        &query,
        first(3),
        [
            rows(&["a-new", "b-new", "b-above"]),
            rows(&["b-in", "b-below", "b-far"]).above().last(),
        ],
    )
    .await;
    let stopped = SourceCoverage::StopsAt {
        at: "2026-03-10T09:00:00Z".parse().expect("an instant"),
        bound: 3,
        rest: Rest::Nowhere,
    };
    assert_eq!(last.coverage[&source("a", "inbox")], stopped);
    assert_eq!(last.coverage[&source("b", "inbox")], SourceCoverage::Whole);
}

/// Mail of two accounts that takes turns, of which `b` has no server that lists it.
fn two_accounts() -> World {
    World::default()
        .with(
            "a",
            &[
                ("a14", "2026-03-14T09:00:00Z"),
                ("a08", "2026-03-08T09:00:00Z"),
                ("a18", "2026-03-18T09:00:00Z"),
            ],
        )
        .with(
            "b",
            &[
                ("b11", "2026-03-11T09:00:00Z"),
                ("b19", "2026-03-19T09:00:00Z"),
                ("b13", "2026-03-13T09:00:00Z"),
                ("b16", "2026-03-16T09:00:00Z"),
                ("b05", "2026-03-05T09:00:00Z"),
            ],
        )
        .held_since("a", "2026-03-15", &[])
        .with_unserved("b")
}

/// The device holds the one account further back than the other, whose server goes on. Each row is
/// in its place, and the mail nobody has is named without a flag.
async fn mail_on_the_device_comes_between_a_servers<F>(answer: &F)
where
    F: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let query = inboxes(&["a", "b"]);
    let (a, b) = (source("a", "inbox"), source("b", "inbox"));
    let world = two_accounts().held_since("b", "2026-03-10", &[]);
    let (page, next) = check(
        answer,
        &world,
        &query,
        &first(3),
        rows(&["b19", "a18", "b16"]),
    )
    .await;
    assert_eq!(page.onward, Onward::Here);
    assert_eq!(page.coverage[&a], ends_at("2026-03-15", true, Rest::Here));
    let on_the_device = ends_at("2026-03-10", false, Rest::Nowhere);
    assert_eq!(page.coverage[&b], on_the_device);
    assert_eq!(page.answered_by[&a], AnsweredBy::Store);

    let second = first(3).after(next.expect("more"));
    let expected = rows(&["a14", "b13", "b11"]);
    let (page, next) = check(answer, &world, &query, &second, expected).await;
    assert_eq!(page.coverage[&a], SourceCoverage::Whole);
    assert_eq!(page.answered_by[&a], AnsweredBy::Both);
    let third = first(3).after(next.expect("more"));
    let (page, _) = check(answer, &world, &query, &third, rows(&["a08"]).last()).await;
    let all_there_is = ends_at("2026-03-10", true, Rest::Nowhere);
    assert_eq!(page.coverage[&b], all_there_is);
    let by = (page.answered_by[&a], page.answered_by[&b]);
    assert_eq!(by, (AnsweredBy::Server, AnsweredBy::Store));
}

/// The store has one mailbox whole and a server the rest of the other.
async fn a_list_that_is_complete_says_so<F>(answer: &F)
where
    F: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let last = walk(
        answer,
        &two_accounts(),
        &inboxes(&["a", "b"]),
        first(2),
        [
            rows(&["b19", "a18"]),
            // The store has the first of these and the server the second.
            rows(&["b16", "a14"]),
            rows(&["b13", "b11"]),
            rows(&["a08", "b05"]).last(),
        ],
    )
    .await;
    let whole = |coverage: &SourceCoverage| *coverage == SourceCoverage::Whole;
    assert!(last.coverage.values().all(whole), "{:?}", last.coverage);
}

/// The list waits where the device's mail ends, and goes on from there in order, as often as the
/// server comes and goes.
async fn a_server_that_is_away_is_waited_for<F>(answer: &F)
where
    F: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let query = inboxes(&["a", "b"]);
    let a = source("a", "inbox");
    let world = two_accounts();
    let away = world.clone().with_failing("a", FailureClass::Retryable);
    // The device has this page whole, whether anyone can be reached or not.
    let newest = rows(&["b19", "a18"]);
    let (_, next) = check(answer, &away, &query, &first(2), newest).await;
    let waiting = ends_at("2026-03-15", true, failed(FailureClass::Retryable));
    let second = first(2).after(next.expect("more"));
    let (page, next) = check(answer, &away, &query, &second, rows(&["b16"])).await;
    assert_eq!(page.onward, Onward::Later);
    assert_eq!(page.coverage[&a], waiting);
    // Asked again it says the same, and keeps the place.
    let again = first(2).after(next.expect("later"));
    let (page, next) = check(answer, &away, &query, &again, rows(&[])).await;
    assert_eq!(page.onward, Onward::Later);
    assert_eq!(page.coverage[&a], waiting);

    let back = first(2).after(next.expect("later"));
    let (_, next) = check(answer, &world, &query, &back, rows(&["a14", "b13"])).await;
    // Away again, below where the device's mail of it ends.
    let gone = first(2).after(next.expect("more"));
    let (page, next) = check(answer, &away, &query, &gone, rows(&[])).await;
    assert_eq!(page.onward, Onward::Later);
    walk(
        answer,
        &world,
        &query,
        first(2).after(next.expect("later")),
        [rows(&["b11", "a08"]), rows(&["b05"]).last()],
    )
    .await;
}

/// Waiting for it would hide the other account's mail until somebody signs in, or for good. What it
/// has after all belongs above that.
async fn a_server_that_will_not_answer_by_itself_is_not<F>(answer: &F)
where
    F: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let query = inboxes(&["a", "b"]);
    let world = two_accounts();
    for class in [FailureClass::Authentication, FailureClass::Permanent] {
        let refused = world.clone().with_failing("a", class);
        let newest = rows(&["b19", "a18", "b16"]);
        let (_, next) = check(answer, &refused, &query, &first(3), newest).await;
        let second = first(3).after(next.expect("more"));
        let older = rows(&["b13", "b11", "b05"]).above();
        let (page, next) = check(answer, &refused, &query, &second, older).await;
        // Nothing more comes until somebody has seen to it.
        assert_eq!(page.onward, Onward::Blocked);
        assert_eq!(
            page.coverage[&source("a", "inbox")],
            ends_at("2026-03-15", true, failed(class))
        );
        let third = first(3).after(next.expect("not the end"));
        let rest = rows(&["a14", "a08"]).above().last();
        check(answer, &world, &query, &third, rest).await;
    }
}

/// The list has gone on without the account, since its server refused or was not given. That it now
/// fails in passing gives nothing to wait for: its older mail comes out of its place all the same.
async fn a_server_that_fails_after_it_was_passed_is_not_waited_for<F>(answer: &F)
where
    F: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let query = inboxes(&["a", "b"]);
    let world = two_accounts();
    let away = world.clone().with_failing("a", FailureClass::Retryable);
    let refused = world
        .clone()
        .with_failing("a", FailureClass::Authentication);
    let left_out = world.clone().with_unserved("a");
    for (without, passes) in [
        (refused, rows(&["b13"]).above()),
        (left_out, rows(&["b13"])),
    ] {
        let begun = [rows(&["b19"]), rows(&["a18"]), rows(&["b16"]), passes];
        let page = walk(answer, &without, &query, first(1), begun).await;
        let next = first(1).after(page.next.expect("more"));
        let older = [rows(&["b11"]).above(), rows(&["b05"]).above()];
        let page = walk(answer, &away, &query, next, older).await;
        assert_eq!(page.onward, Onward::Later);
        let end = ends_at("2026-03-15", true, failed(FailureClass::Retryable));
        assert_eq!(page.coverage[&source("a", "inbox")], end);
        let back = first(1).after(page.next.expect("later"));
        let rest = [rows(&["a14"]).above(), rows(&["a08"]).above().last()];
        walk(answer, &world, &query, back, rest).await;
    }
}

/// No sync has finished with it and no server lists it. The list goes on without it, and is not at
/// its end.
async fn a_mailbox_nobody_has_yet<F>(answer: &F)
where
    F: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let query = inboxes(&["a", "b"]);
    let world = two_accounts();
    let unsynced = world.clone().with_away("b", "inbox");
    let whole = rows(&["a18", "a14", "a08"]);
    let (page, next) = check(answer, &unsynced, &query, &first(3), whole).await;
    assert_eq!(page.onward, Onward::Later);
    let b = source("b", "inbox");
    let not_held = SourceCoverage::Unavailable(Unavailable::NotHeld);
    assert_eq!(page.coverage[&b], not_held);
    assert!(!page.answered_by.contains_key(&b));
    let synced = first(3).after(next.expect("not the end"));
    let above = rows(&["b19", "b16", "b13"]).above();
    check(answer, &world, &query, &synced, above).await;
}

/// The device has all of Sent and not of the inbox, and one old message is in both.
async fn one_message_in_two_mailboxes_held_to_different_depths<F>(answer: &F)
where
    F: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let world = World::default()
        .with(
            "a",
            &[
                ("old", "2026-03-10T09:00:00Z"),
                ("sent", "2026-03-11T09:00:00Z"),
                ("older", "2026-03-09T09:00:00Z"),
                ("new", "2026-03-20T09:00:00Z"),
            ],
        )
        .filed("old", &["inbox", "sent"])
        .filed("sent", &["sent"])
        .held_since("a", "2026-03-15", &["sent"]);
    walk(
        answer,
        &world,
        &mailboxes_of_a(&["inbox", "sent"]),
        first(3),
        [rows(&["new", "sent", "old"]), rows(&["older"]).last()],
    )
    .await;
}

/// The device has every message of the first instant it holds, more than the server reads of one
/// second. Only what is older is asked for.
async fn a_full_second_at_the_very_end_of_the_copy<F>(answer: &F)
where
    F: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let world = World::default()
        .with("a", &CROWD.map(|key| (key, "2026-03-15T00:00:00Z")))
        .with("a", &[("a-old", "2026-03-14T23:59:59Z")])
        .held_since("a", "2026-03-15", &[]);
    walk(
        answer,
        &world,
        &inboxes(&["a"]),
        first(3),
        [
            rows(&["t5", "t4", "t3"]),
            rows(&["t2", "t1", "a-old"]).last(),
        ],
    )
    .await;
}
