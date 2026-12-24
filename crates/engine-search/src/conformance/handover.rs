//! A list one answerer begins and another ends.

use super::{
    Answer, World, check, rows, walk,
    world::{first, fortnight, inboxes, mailboxes_of_a, source},
};
use crate::{MailListQuery, Onward, PageRequest, Rest, SourceCoverage};

/// Runs the cases of a copy that ends at a date: `copy` answers from one
/// ([`World::held`]), `whole` from the mail itself. Returns how many there were.
///
/// # Panics
///
/// When either does not answer as the rule says.
pub async fn run_copy<C, W>(copy: C, whole: W) -> usize
where
    C: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
    W: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    a_copy_ends_and_the_server_goes_on(&copy, &whole).await;
    pages_from_each_in_turn(&copy, &whole).await;
    a_copy_that_ends_holds_back_the_rest_of_the_list(&copy, &whole).await;
    one_message_in_two_mailboxes_held_to_different_depths(&copy, &whole).await;
    4
}

/// Runs the cases of more messages in one second than an answerer reads: `bounded` reads at most
/// **three** of one second, `roomy` any number. Returns how many there were.
///
/// # Panics
///
/// When either does not answer as the rule says.
pub async fn run_bounded<B, R>(bounded: B, roomy: R) -> usize
where
    B: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
    R: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    as_many_as_the_bound(&bounded).await;
    more_than_the_bound(&bounded, &roomy).await;
    a_place_inside_a_crowded_second(&bounded, &roomy).await;
    a_crowded_second_holds_back_the_rest_of_the_list(&bounded, &roomy).await;
    4
}

async fn a_copy_ends_and_the_server_goes_on<C, W>(copy: &C, whole: &W)
where
    C: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
    W: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let query = inboxes(&["a"]);
    let world = fortnight().held_since("a", "2026-03-15", &[]);
    let ends_at = |reached| SourceCoverage::EndsAt {
        since: "2026-03-15T00:00:00Z".parse().expect("an instant"),
        reached,
        rest: Rest::Elsewhere,
    };
    let inbox = source("a", "inbox");
    let (page, next) = check(copy, &world, &query, &first(2), rows(&["m01", "m02"])).await;
    assert_eq!(page.coverage[&inbox], ends_at(false));
    let page = walk(
        copy,
        &world,
        &query,
        first(2).after(next.expect("more")),
        [
            rows(&["m05", "m04"]),
            rows(&["m03", "m06"]),
            rows(&["m07", "m08"]),
        ],
    )
    .await;
    assert_eq!(page.coverage[&inbox], ends_at(true));
    assert_eq!(page.onward, Onward::Elsewhere, "the copy has no more");

    let next = first(2).after(page.next.expect("the list goes on"));
    // Asked again, the copy says the same and keeps the place.
    let (again, _) = check(copy, &world, &query, &next, rows(&[])).await;
    assert_eq!(again.coverage[&inbox], ends_at(true));
    walk(
        whole,
        &world,
        &query,
        first(2).after(again.next.expect("the list goes on")),
        [
            rows(&["m09", "m10"]),
            rows(&["m11", "m12"]),
            rows(&["m14"]).last(),
        ],
    )
    .await;
}

/// One account is held back to a day and the other whole. The page stops at that day, short of its
/// limit: what the first has below it is the server's to say, and belongs between the older mail
/// of the other.
async fn a_copy_that_ends_holds_back_the_rest_of_the_list<C, W>(copy: &C, whole: &W)
where
    C: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
    W: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let query = inboxes(&["a", "b"]);
    let world = World::default()
        .with(
            "a",
            &[
                ("a18", "2026-03-18T09:00:00Z"),
                ("a12", "2026-03-12T09:00:00Z"),
                ("a14", "2026-03-14T09:00:00Z"),
            ],
        )
        .with(
            "b",
            &[
                ("b11", "2026-03-11T09:00:00Z"),
                ("b15", "2026-03-15T00:00:00Z"),
                ("b13", "2026-03-13T09:00:00Z"),
                ("b14", "2026-03-14T23:59:59Z"),
                ("b19", "2026-03-19T09:00:00Z"),
            ],
        )
        .held_since("a", "2026-03-15", &[]);
    let (page, next) = check(
        copy,
        &world,
        &query,
        &first(50),
        rows(&["b19", "a18", "b15"]),
    )
    .await;
    assert!(!page.more(), "asked again it can give no more");
    assert_eq!(
        page.coverage[&source("a", "inbox")],
        SourceCoverage::EndsAt {
            since: "2026-03-15T00:00:00Z".parse().expect("an instant"),
            reached: true,
            rest: Rest::Elsewhere,
        }
    );
    assert_eq!(page.coverage[&source("b", "inbox")], SourceCoverage::Whole);
    let next = first(50).after(next.expect("the list goes on"));
    let (page, _) = check(copy, &world, &query, &next, rows(&[])).await;
    assert!(!page.more());
    walk(
        whole,
        &world,
        &query,
        next,
        [rows(&["b14", "a14", "b13", "a12", "b11"]).last()],
    )
    .await;
}

/// Sent is held over its whole history and the inbox is not, and one old message is in both.
async fn one_message_in_two_mailboxes_held_to_different_depths<C, W>(copy: &C, whole: &W)
where
    C: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
    W: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let query = mailboxes_of_a(&["inbox", "sent"]);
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
    let (page, next) = check(copy, &world, &query, &first(50), rows(&["new"])).await;
    assert!(!page.more());
    walk(
        whole,
        &world,
        &query,
        first(2).after(next.expect("the list goes on")),
        [rows(&["sent", "old"]), rows(&["older"]).last()],
    )
    .await;
}

async fn pages_from_each_in_turn<C, W>(copy: &C, whole: &W)
where
    C: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
    W: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let (world, query) = (fortnight(), inboxes(&["a"]));
    let (_, next) = check(
        whole,
        &world,
        &query,
        &first(3),
        rows(&["m01", "m02", "m05"]),
    )
    .await;
    let second = first(3).after(next.expect("more"));
    let (_, next) = check(copy, &world, &query, &second, rows(&["m04", "m03", "m06"])).await;
    let third = first(3).after(next.expect("more"));
    check(whole, &world, &query, &third, rows(&["m07", "m08", "m09"])).await;
}

/// `count` messages of one second, `t1` up, between one newer and one older.
fn crowd(count: usize) -> World {
    let crowd = ["t2", "t5", "t1", "t4", "t3"];
    let mut keys: Vec<&str> = crowd.into_iter().collect();
    keys.retain(|key| key[1..].parse::<usize>().is_ok_and(|n| n <= count));
    let crowd: Vec<(&str, &str)> = keys
        .into_iter()
        .map(|key| (key, "2026-03-10T09:00:00Z"))
        .collect();
    World::default()
        .with("a", &[("old", "2026-03-09T09:00:00Z")])
        .with("a", &crowd)
        .with("a", &[("new", "2026-03-10T09:00:01Z")])
}

async fn as_many_as_the_bound<B>(bounded: &B)
where
    B: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    walk(
        bounded,
        &crowd(3),
        &inboxes(&["a"]),
        first(2),
        [
            rows(&["new", "t3"]),
            rows(&["t2", "t1"]),
            rows(&["old"]).last(),
        ],
    )
    .await;
}

fn stopped() -> SourceCoverage {
    SourceCoverage::StopsAt {
        at: "2026-03-10T09:00:00Z".parse().expect("an instant"),
        bound: 3,
        rest: Rest::Elsewhere,
    }
}

async fn more_than_the_bound<B, R>(bounded: &B, roomy: &R)
where
    B: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
    R: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let (world, query) = (crowd(5), inboxes(&["a"]));
    let (page, next) = check(bounded, &world, &query, &first(2), rows(&["new"])).await;
    assert_eq!(page.coverage[&source("a", "inbox")], stopped());
    assert_eq!(page.onward, Onward::Elsewhere, "it goes no further");
    let next = first(2).after(next.expect("the list goes on"));
    let (page, _) = check(bounded, &world, &query, &next, rows(&[])).await;
    assert_eq!(page.coverage[&source("a", "inbox")], stopped());
    walk(
        roomy,
        &world,
        &query,
        next,
        [
            rows(&["t5", "t4"]),
            rows(&["t3", "t2"]),
            rows(&["t1", "old"]).last(),
        ],
    )
    .await;
}

/// The place was reached by an answerer that could: the bounded one still says it cannot, rather
/// than passing the rest of the second by.
async fn a_place_inside_a_crowded_second<B, R>(bounded: &B, roomy: &R)
where
    B: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
    R: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let (world, query) = (crowd(5), inboxes(&["a"]));
    let (_, next) = check(roomy, &world, &query, &first(3), rows(&["new", "t5", "t4"])).await;
    let next = first(3).after(next.expect("more"));
    let (page, _) = check(bounded, &world, &query, &next, rows(&[])).await;
    assert_eq!(page.coverage[&source("a", "inbox")], stopped());
}

/// What another account has in or below a second one could not be read in waits for it.
async fn a_crowded_second_holds_back_the_rest_of_the_list<B, R>(bounded: &B, roomy: &R)
where
    B: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
    R: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let query = inboxes(&["a", "b"]);
    let world = crowd(5).with(
        "b",
        &[
            ("b-below", "2026-03-09T12:00:00Z"),
            ("b-above", "2026-03-10T09:00:01Z"),
            ("b-in", "2026-03-10T09:00:00Z"),
        ],
    );
    let (page, next) = check(
        bounded,
        &world,
        &query,
        &first(4),
        rows(&["new", "b-above"]),
    )
    .await;
    assert_eq!(page.coverage[&source("a", "inbox")], stopped());
    assert!(!page.more());
    walk(
        roomy,
        &world,
        &query,
        first(9).after(next.expect("the list goes on")),
        [rows(&["t5", "t4", "t3", "t2", "t1", "b-in", "b-below", "old"]).last()],
    )
    .await;
}
