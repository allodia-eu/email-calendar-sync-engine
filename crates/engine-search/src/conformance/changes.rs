//! A list read from a store and the servers together, while how much of a mailbox either of them
//! has changes between two pages.

use super::{
    Answer, World, check, rows,
    store_and_servers::ends_at,
    walk,
    world::{first, inboxes, mailboxes_of_a, source},
};
use crate::{MailListQuery, Onward, PageRequest, Rest, SourceCoverage};

/// Mail of two accounts, of which the device holds `b` whole. `b` has no server that lists it.
fn two_accounts() -> World {
    World::default()
        .with(
            "a",
            &[
                ("a12", "2026-03-12T09:00:00Z"),
                ("a02", "2026-03-02T09:00:00Z"),
                ("a20", "2026-03-20T09:00:00Z"),
                ("a08", "2026-03-08T09:00:00Z"),
                ("a16", "2026-03-16T09:00:00Z"),
            ],
        )
        .with(
            "b",
            &[
                ("b10", "2026-03-10T09:00:00Z"),
                ("b01", "2026-03-01T09:00:00Z"),
                ("b18", "2026-03-18T09:00:00Z"),
                ("b05", "2026-03-05T09:00:00Z"),
            ],
        )
        .with_unserved("b")
}

/// The first two pages where the device has `a` from the fifteenth on, and nobody the rest. The
/// second goes on below that. Gives what asks for the third.
async fn past_the_end_of_a<F>(answer: &F, world: &World) -> PageRequest
where
    F: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let query = inboxes(&["a", "b"]);
    let page = walk(
        answer,
        world,
        &query,
        first(2),
        [rows(&["a20", "b18"]), rows(&["a16", "b10"])],
    )
    .await;
    assert_eq!(page.onward, Onward::Here);
    let end = ends_at("2026-03-15", true, Rest::Nowhere);
    assert_eq!(page.coverage[&source("a", "inbox")], end);
    first(2).after(page.next.expect("more"))
}

/// A sync fetches a mailbox's older mail after the list has gone on without it. What was passed by
/// is given, above rows given before, and a list that has it all says so.
pub(super) async fn a_copy_goes_deeper_after_it_was_passed<F>(answer: &F)
where
    F: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let query = inboxes(&["a", "b"]);
    let a = source("a", "inbox");
    let whole = two_accounts().with_unserved("a");
    let held = whole.clone().held_since("a", "2026-03-15", &[]);
    let third = past_the_end_of_a(answer, &held).await;
    let last = walk(
        answer,
        &whole,
        &query,
        third.clone(),
        [
            rows(&["a12", "a08"]).above(),
            rows(&["b05", "a02"]),
            rows(&["b01"]).last(),
        ],
    )
    .await;
    assert_eq!(last.coverage[&a], SourceCoverage::Whole);

    // Only some of it, and the list goes on without the rest once more.
    let deeper = whole.clone().held_since("a", "2026-03-10", &[]);
    let above = rows(&["a12", "b05"]).above();
    let (page, next) = check(answer, &deeper, &query, &third, above).await;
    let end = ends_at("2026-03-10", true, Rest::Nowhere);
    assert_eq!(page.coverage[&a], end);
    let fourth = first(2).after(next.expect("more"));
    let end = rows(&["a08", "a02"]).above();
    check(answer, &whole, &query, &fourth, end).await;
    // Nothing of what was passed by is asked for where there is still nobody who has it.
    let (page, _) = check(answer, &held, &query, &third, rows(&["b05", "b01"]).last()).await;
    let end = ends_at("2026-03-15", true, Rest::Nowhere);
    assert_eq!(page.coverage[&a], end, "and it is not said to be whole");
}

/// The host gives an account only after the list has gone on without its server.
pub(super) async fn an_account_is_served_only_after_it_was_passed<F>(answer: &F)
where
    F: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let served = two_accounts().held_since("a", "2026-03-15", &[]);
    let left_out = served.clone().with_unserved("a");
    let third = past_the_end_of_a(answer, &left_out).await;
    let last = walk(
        answer,
        &served,
        &inboxes(&["a", "b"]),
        third,
        [
            rows(&["a12", "a08"]).above(),
            rows(&["b05", "a02"]),
            rows(&["b01"]).last(),
        ],
    )
    .await;
    let whole = |coverage: &SourceCoverage| *coverage == SourceCoverage::Whole;
    assert!(last.coverage.values().all(whole), "{:?}", last.coverage);
}

/// A mailbox passed at its end beside another of its account, which had one message of both. That
/// one is not given again when the first goes deeper.
pub(super) async fn a_mailbox_goes_deeper_beside_another_of_its_account<F>(answer: &F)
where
    F: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let query = mailboxes_of_a(&["inbox", "sent"]);
    let whole = World::default()
        .with(
            "a",
            &[
                ("both", "2026-03-10T09:00:00Z"),
                ("inbox-old", "2026-03-09T09:00:00Z"),
                ("new", "2026-03-20T09:00:00Z"),
                ("sent", "2026-03-11T09:00:00Z"),
                ("sent-old", "2026-03-08T09:00:00Z"),
                ("sent-older", "2026-03-07T09:00:00Z"),
            ],
        )
        .filed("both", &["inbox", "sent"])
        .filed("sent", &["sent"])
        .filed("sent-old", &["sent"])
        .filed("sent-older", &["sent"])
        .with_unserved("a");
    let held = whole.clone().held_since("a", "2026-03-15", &["sent"]);
    // The inbox has nothing more, so nothing says that a page of the other might repeat.
    let page = walk(
        answer,
        &held,
        &query,
        first(2),
        [rows(&["new", "sent"]), rows(&["both", "sent-old"])],
    )
    .await;
    let third = first(2).after(page.next.expect("more"));
    let end = rows(&["inbox-old", "sent-older"]).above().last();
    check(answer, &whole, &query, &third, end).await;
}

/// The device drops mail the list has not come to yet. A server goes on in its place. Where there
/// is none the list goes on without it, and has it should it be fetched again.
pub(super) async fn a_copy_is_pruned_below_where_the_list_is<F>(answer: &F)
where
    F: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let query = inboxes(&["a", "b"]);
    let served = two_accounts();
    let whole = served.clone().with_unserved("a");
    for (world, is_served) in [(served, true), (whole, false)] {
        let begun = [rows(&["a20", "b18"]), rows(&["a16", "a12"])];
        let page = walk(answer, &world, &query, first(2), begun).await;
        let third = first(2).after(page.next.expect("more"));
        let pruned = world.clone().held_since("a", "2026-03-18", &[]);
        if is_served {
            let rest = [
                rows(&["b10", "a08"]),
                rows(&["b05", "a02"]),
                rows(&["b01"]).last(),
            ];
            walk(answer, &pruned, &query, third, rest).await;
            continue;
        }
        let (page, next) = check(answer, &pruned, &query, &third, rows(&["b10", "b05"])).await;
        let end = ends_at("2026-03-18", true, Rest::Nowhere);
        assert_eq!(page.coverage[&source("a", "inbox")], end);
        let fourth = first(3).after(next.expect("more"));
        let rest = rows(&["a08", "a02", "b01"]).above().last();
        check(answer, &world, &query, &fourth, rest).await;
    }
}
