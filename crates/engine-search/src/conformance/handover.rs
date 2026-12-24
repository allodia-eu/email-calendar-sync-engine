//! A list one answerer begins and another ends.

use super::{
    Answer, World, check, rows, walk,
    world::{first, fortnight, inboxes, source},
};
use crate::{MailListQuery, PageRequest, SourceCoverage};

/// Runs the cases of a copy that ends at a date: `copy` answers from one
/// ([`World::copy_since`]), `whole` from the mail itself. Returns how many there were.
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
    2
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
    3
}

async fn a_copy_ends_and_the_server_goes_on<C, W>(copy: &C, whole: &W)
where
    C: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
    W: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let (mut world, query) = (fortnight(), inboxes(&["a"]));
    world.copy_since = Some("2026-03-15".parse().expect("a date"));
    let ends_at = |reached| SourceCoverage::EndsAt {
        since: "2026-03-15T00:00:00Z".parse().expect("an instant"),
        reached,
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
    assert!(!page.more, "the copy has no more");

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
    assert!(!page.more, "this answerer goes no further");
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
