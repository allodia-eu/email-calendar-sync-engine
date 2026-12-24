//! The cases of [`run_all`](super::run_all).

use core::time::Duration;

use super::{
    Answer, World, authority, check, is_unavailable, keys, rows, walk,
    world::{first, fortnight, inboxes, source},
};
use crate::{
    Authority, Continuation, ContinuationError, MailListQuery, PageRequest, SourceCoverage,
};

/// The rule itself: newest first, three messages of one second by key descending whatever order
/// they are held in, the last page known to be the last.
pub(super) async fn pages_of_two_and_of_fifty<F>(answer: &F)
where
    F: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let (world, query) = (fortnight(), inboxes(&["a"]));
    let last = walk(
        answer,
        &world,
        &query,
        first(2),
        [
            rows(&["m01", "m02"]),
            rows(&["m05", "m04"]),
            rows(&["m03", "m06"]),
            rows(&["m07", "m08"]),
            rows(&["m09", "m10"]),
            rows(&["m11", "m12"]),
            rows(&["m14"]).last(),
        ],
    )
    .await;
    assert!(!last.more());
    assert_eq!(last.coverage[&source("a", "inbox")], SourceCoverage::Whole);
    walk(
        answer,
        &world,
        &query,
        first(50),
        [rows(&[
            "m01", "m02", "m05", "m04", "m03", "m06", "m07", "m08", "m09", "m10", "m11", "m12",
            "m14",
        ])
        .last()],
    )
    .await;
}

/// 120 messages in pages of 50, a cut falling inside seven messages of one second.
pub(super) async fn a_long_list_read_fifty_at_a_time<F>(answer: &F)
where
    F: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    // Written down in the list's order: a minute older each time, seven to a minute, and within
    // one the keys fall.
    let list: Vec<(String, String)> = (0..120)
        .map(|n| {
            let (minute, place) = (59 - n / 7, 6 - n % 7);
            let key = format!("k{minute}-{place}");
            (key, format!("2026-03-10T10:{minute}:00Z"))
        })
        .collect();
    // Held the other way round, so that neither a page nor a tie is right by accident.
    let held: Vec<(&str, &str)> = list
        .iter()
        .rev()
        .map(|(key, at)| (key.as_str(), at.as_str()))
        .collect();
    let world = World::default().with("a", &held);
    let mut request = first(50);
    for expected in list.chunks(50) {
        let page = answer(&world, &inboxes(&["a"]), &request)
            .await
            .expect("a page");
        let expected: Vec<&str> = expected.iter().map(|(key, _)| key.as_str()).collect();
        assert_eq!(keys(&page), expected);
        request.continuation = page.next;
    }
    assert_eq!(request.continuation, None);
}

/// The row a page ended at, and one inside its second, are gone when the next page is asked for:
/// nothing is skipped and nothing is given twice.
pub(super) async fn the_row_a_page_ended_at_goes<F>(answer: &F)
where
    F: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let query = inboxes(&["a"]);
    let world = fortnight();
    let (_, next) = check(answer, &world, &query, &first(2), rows(&["m01", "m02"])).await;
    let world = world.without("m02");
    let second = first(2).after(next.expect("more"));
    let (_, next) = check(answer, &world, &query, &second, rows(&["m05", "m04"])).await;
    let world = world.without("m04").without("m05");
    walk(
        answer,
        &world,
        &query,
        first(2).after(next.expect("more")),
        [
            rows(&["m03", "m06"]),
            rows(&["m07", "m08"]),
            rows(&["m09", "m10"]),
        ],
    )
    .await;
}

/// Mail newer than the place reached moves nothing, and is not given late: the list was begun
/// before it. Mail older than the place is where it belongs.
pub(super) async fn mail_arrives_between_two_pages<F>(answer: &F)
where
    F: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let query = inboxes(&["a"]);
    let world = fortnight();
    let (_, next) = check(answer, &world, &query, &first(2), rows(&["m01", "m02"])).await;
    let world = world.with(
        "a",
        &[
            ("new", "2026-03-21T09:00:00Z"),
            ("m02b", "2026-03-19T09:00:00Z"),
            ("filed", "2026-03-18T10:00:00Z"),
        ],
    );
    walk(
        answer,
        &world,
        &query,
        first(2).after(next.expect("more")),
        [rows(&["filed", "m05"]), rows(&["m04", "m03"])],
    )
    .await;
}

/// One account's rows of the 10th and the 7th, another's of the 9th and the 8th: the first page
/// read both accounts and used one row of each, and the next must not lose what was read beyond.
pub(super) async fn two_accounts_take_turns<F>(answer: &F)
where
    F: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let world = World::default()
        .with(
            "a",
            &[
                ("a07", "2026-03-07T09:00:00Z"),
                ("a10", "2026-03-10T09:00:00Z"),
            ],
        )
        .with(
            "b",
            &[
                ("b08", "2026-03-08T09:00:00Z"),
                ("b09", "2026-03-09T09:00:00Z"),
            ],
        );
    walk(
        answer,
        &world,
        &inboxes(&["a", "b"]),
        first(2),
        [rows(&["a10", "b09"]), rows(&["b08", "a07"]).last()],
    )
    .await;
}

/// A message filed in both mailboxes of a list is one row of it, on whichever page.
pub(super) async fn two_mailboxes_of_one_account<F>(answer: &F)
where
    F: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let world = fortnight()
        .filed("m02", &["inbox", "project"])
        .filed("m04", &["project"])
        .filed("m05", &["project", "inbox"])
        .filed("m06", &["elsewhere"]);
    let query = MailListQuery::newest([source("a", "inbox"), source("a", "project")]);
    walk(
        answer,
        &world,
        &query,
        first(2),
        [
            rows(&["m01", "m02"]),
            rows(&["m05", "m04"]),
            rows(&["m03", "m07"]),
        ],
    )
    .await;
}

/// An account that did not answer keeps its place, and its rows come when it does: each once, and
/// flagged while they belong above what was given.
pub(super) async fn an_account_comes_back<F>(answer: &F)
where
    F: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let query = inboxes(&["a", "b"]);
    let (a, b) = (source("a", "inbox"), source("b", "inbox"));
    let world = World::default()
        .with(
            "a",
            &[
                ("m09", "2026-03-14T09:00:00Z"),
                ("m03", "2026-03-18T09:00:00Z"),
                ("m05", "2026-03-18T09:00:00Z"),
                ("m01", "2026-03-20T09:00:00Z"),
                ("m07", "2026-03-16T09:00:00Z"),
            ],
        )
        .with(
            "b",
            &[
                ("m04", "2026-03-18T09:00:00Z"),
                ("m02", "2026-03-19T09:00:00Z"),
                ("m10", "2026-03-13T09:00:00Z"),
                ("m08", "2026-03-15T09:00:00Z"),
                ("m06", "2026-03-17T09:00:00Z"),
            ],
        );
    let without = world.clone().with_away("b", "inbox");
    let (page, next) = check(answer, &without, &query, &first(2), rows(&["m01", "m05"])).await;
    assert!(!is_unavailable(page.coverage[&a]), "{:?}", page.coverage);
    assert!(is_unavailable(page.coverage[&b]), "{:?}", page.coverage);
    assert_eq!(page.total, None, "nobody knows how many there are");

    let last = walk(
        answer,
        &world,
        &query,
        first(2).after(next.expect("more")),
        [
            rows(&["m02", "m04"]).above(),
            rows(&["m03", "m06"]),
            rows(&["m07", "m08"]),
            rows(&["m09", "m10"]).last(),
        ],
    )
    .await;
    assert_eq!(last.coverage[&b], SourceCoverage::Whole);

    // Nobody answers: no rows, nothing more from here now, and the list not at its end.
    let nobody = world.with_away("a", "inbox").with_away("b", "inbox");
    let (page, next) = check(answer, &nobody, &query, &first(2), rows(&[])).await;
    assert!(!page.more() && next.is_some());
}

/// Every page of what came back is flagged for as long as it is above **any** row given, and not
/// only the page before.
pub(super) async fn an_account_comes_back_with_pages_of_newer_mail<F>(answer: &F)
where
    F: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let query = inboxes(&["a", "b"]);
    let world = World::default()
        .with(
            "a",
            &[
                ("a08", "2026-03-08T09:00:00Z"),
                ("a10", "2026-03-10T09:00:00Z"),
                ("a09", "2026-03-09T09:00:00Z"),
            ],
        )
        .with(
            "b",
            &[
                ("b17", "2026-03-17T09:00:00Z"),
                ("b19", "2026-03-19T09:00:00Z"),
                ("b07", "2026-03-07T09:00:00Z"),
                ("b20", "2026-03-20T09:00:00Z"),
                ("b18", "2026-03-18T09:00:00Z"),
            ],
        );
    let without = world.clone().with_away("b", "inbox");
    let (_, next) = check(answer, &without, &query, &first(2), rows(&["a10", "a09"])).await;
    walk(
        answer,
        &world,
        &query,
        first(2).after(next.expect("more")),
        [
            rows(&["b20", "b19"]).above(),
            rows(&["b18", "b17"]).above(),
            rows(&["a08", "b07"]).last(),
        ],
    )
    .await;
}

/// A continuation goes only with the list, the authority and the time it was made for.
pub(super) async fn a_continuation_of_something_else<F>(answer: &F)
where
    F: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let (world, query) = (fortnight(), inboxes(&["a"]));
    let begun = first(2)
        .under(authority())
        .valid_for(Duration::from_secs(60));
    let (_, next) = check(answer, &world, &query, &begun, rows(&["m01", "m02"])).await;
    let next = next.expect("more");
    let second = begun.after(next.clone());
    check(answer, &world, &query, &second, rows(&["m05", "m04"])).await;

    let refused = async |query: &MailListQuery, request: PageRequest| {
        answer(&world, query, &request)
            .await
            .expect_err("a refusal")
    };
    let archive = MailListQuery::newest([source("a", "archive")]);
    for other in [archive, inboxes(&["b"]), inboxes(&["a", "b"])] {
        assert_eq!(
            refused(&other, second.clone()).await,
            ContinuationError::OtherQuery
        );
    }
    assert_eq!(
        refused(&query, second.clone().under(Authority::new("generation 8"))).await,
        ContinuationError::OtherAuthority
    );
    let mut late = second.clone();
    late.now = "2026-04-01T12:01:00Z".parse().expect("an instant");
    assert_eq!(refused(&query, late).await, ContinuationError::Expired);
    // `{"v":2}`, and half of a continuation.
    let other = second.clone().after(Continuation::new("eyJ2IjoyfQ"));
    assert_eq!(
        refused(&query, other).await,
        ContinuationError::OtherVersion
    );
    let half = &next.as_str()[..next.as_str().len() / 2];
    assert_eq!(
        refused(&query, second.after(Continuation::new(half))).await,
        ContinuationError::Malformed
    );
}
