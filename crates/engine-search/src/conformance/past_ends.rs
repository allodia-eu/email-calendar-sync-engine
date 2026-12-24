//! A list whose copy ends where no server goes on, read [past that end](PageRequest::past_ends).

use super::{
    Answer, World, check, rows,
    world::{first, inboxes, source},
};
use crate::{MailListQuery, Onward, PageRequest, QueryPage, SourceCoverage, Unavailable};

/// Runs the cases of a copy that ends and a server that cannot go on for every account:
/// `copy` answers from a copy ([`World::held`]), `server` for the accounts it serves
/// ([`World::serves`]). Returns how many there were.
///
/// # Panics
///
/// When either does not answer as the rule says.
pub async fn run_past_ends<C, S>(copy: C, server: S) -> usize
where
    C: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
    S: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    one_account_of_two_is_served(&copy, &server).await;
    no_account_is_served(&copy, &server).await;
    2
}

/// Runs the case of a second no answerer reads whole: `copy` ends above it, and `bounded` reads at
/// most **three** messages of one second. Returns how many cases there were.
///
/// # Panics
///
/// When either does not answer as the rule says.
pub async fn run_past_a_crowd<C, B>(copy: C, bounded: B) -> usize
where
    C: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
    B: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    a_second_the_server_cannot_read_whole(&copy, &bounded).await;
    1
}

fn ends_at(day: &str) -> SourceCoverage {
    SourceCoverage::EndsAt {
        since: format!("{day}T00:00:00Z").parse().expect("an instant"),
        reached: true,
    }
}

/// Asks for the page after `page`, which has to say that it gave nothing and got nowhere.
async fn is_stuck<F>(
    answer: &F,
    world: &World,
    query: &MailListQuery,
    request: PageRequest,
) -> QueryPage
where
    F: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let page = answer(world, query, &request).await.expect("a page");
    assert_eq!(page.rows, []);
    assert_eq!(page.onward, Onward::Stuck);
    assert!(page.next.is_some(), "it is not the end");
    page
}

/// The server goes on with one mailbox. The other has older mail on this device, which nobody else
/// has.
async fn one_account_of_two_is_served<C, S>(copy: &C, server: &S)
where
    C: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
    S: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let query = inboxes(&["a", "b"]);
    let (a, b) = (source("a", "inbox"), source("b", "inbox"));
    let mail = World::default()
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
        .with_unserved("b");
    let world = mail.clone().held_since("b", "2026-03-10", &[]);

    // Above every end, asking to go past them changes nothing.
    let one = rows(&["b19"]);
    check(copy, &world, &query, &first(1).past_ends(), one).await;
    let whole = rows(&["b19", "a18", "b16"]);
    let (page, next) = check(copy, &world, &query, &first(50), whole).await;
    assert_eq!(page.onward, Onward::Elsewhere);
    let next = first(50).after(next.expect("the list goes on"));
    is_stuck(copy, &world, &query, next.clone()).await;

    let (page, next) = check(server, &world, &query, &next, rows(&["a14", "a08"])).await;
    assert_eq!(page.onward, Onward::Elsewhere);
    assert_eq!(page.coverage[&a], SourceCoverage::Whole);
    assert!(matches!(
        page.coverage[&b],
        SourceCoverage::Unavailable(Unavailable::NotServed | Unavailable::NotHeld)
    ));
    let next = first(1).after(next.expect("the list goes on"));
    is_stuck(server, &world, &query, next.clone()).await;
    is_stuck(copy, &world, &query, next.clone()).await;

    let request = next.past_ends();
    let (page, next) = check(copy, &world, &query, &request, rows(&["b13"]).above()).await;
    assert_eq!(page.onward, Onward::Here);
    let request = first(1).after(next.expect("more")).past_ends();
    let (page, next) = check(copy, &world, &query, &request, rows(&["b11"]).above()).await;
    assert_eq!(page.onward, Onward::Elsewhere);
    assert_eq!(page.coverage[&a], ends_at("2026-03-15"));
    assert_eq!(page.coverage[&b], ends_at("2026-03-10"));

    // Nobody has more, and both say so.
    let next = first(50).after(next.expect("it is not the end"));
    is_stuck(server, &world, &query, next.clone()).await;
    is_stuck(copy, &world, &query, next.clone().past_ends()).await;
    // Until a sync reaches further back.
    let world = mail.held_since("b", "2026-03-01", &[]);
    let older = rows(&["b05"]).above();
    check(copy, &world, &query, &next.past_ends(), older).await;
}

/// Two accounts no server lists: one is on the device whole, the other back to a day.
async fn no_account_is_served<C, S>(copy: &C, server: &S)
where
    C: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
    S: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let query = inboxes(&["b", "c"]);
    let mail = World::default()
        .with(
            "b",
            &[
                ("b13", "2026-03-13T09:00:00Z"),
                ("b18", "2026-03-18T09:00:00Z"),
                ("b11", "2026-03-11T09:00:00Z"),
            ],
        )
        .with(
            "c",
            &[
                ("c12", "2026-03-12T09:00:00Z"),
                ("c17", "2026-03-17T09:00:00Z"),
            ],
        )
        .with_unserved("b")
        .with_unserved("c");
    let world = mail.clone().held_since("c", "2026-03-15", &[]);
    let newest = rows(&["b18", "c17"]);
    let (page, next) = check(copy, &world, &query, &first(50), newest).await;
    assert_eq!(page.onward, Onward::Elsewhere);
    let next = first(50).after(next.expect("the list goes on"));
    is_stuck(server, &world, &query, next.clone()).await;

    let older = rows(&["b13", "b11"]).above();
    let (page, next) = check(copy, &world, &query, &next.past_ends(), older).await;
    assert_eq!(page.coverage[&source("b", "inbox")], SourceCoverage::Whole);
    assert_eq!(page.coverage[&source("c", "inbox")], ends_at("2026-03-15"));
    let next = first(50).after(next.expect("it is not the end"));
    is_stuck(copy, &world, &query, next.clone().past_ends()).await;
    is_stuck(server, &world, &query, next.clone()).await;

    // The rest of the account comes, and belongs above what was given.
    let rest = rows(&["c12"]).above().last();
    check(copy, &mail, &query, &next, rest).await;
}

/// Five messages of one second in one account, which the copy does not reach and the server reads
/// three of.
async fn a_second_the_server_cannot_read_whole<C, B>(copy: &C, bounded: &B)
where
    C: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
    B: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let query = inboxes(&["a", "b"]);
    let a = source("a", "inbox");
    let crowd = ["t2", "t5", "t1", "t4", "t3"].map(|key| (key, "2026-03-10T09:00:00Z"));
    let world = World::default()
        .with("a", &crowd)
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
                ("b-in", "2026-03-10T09:00:00Z"),
                ("b-below", "2026-03-09T09:00:00Z"),
                ("b-above", "2026-03-10T09:00:01Z"),
            ],
        )
        .held_since("a", "2026-03-11", &[]);
    let (_, next) = check(copy, &world, &query, &first(3), rows(&["a-new"])).await;
    let next = first(3).after(next.expect("the list goes on"));
    let (page, next) = check(bounded, &world, &query, &next, rows(&["b-above"])).await;
    let stopped = SourceCoverage::StopsAt {
        at: "2026-03-10T09:00:00Z".parse().expect("an instant"),
        bound: 3,
    };
    assert_eq!(page.onward, Onward::Elsewhere);
    assert_eq!(page.coverage[&a], stopped);
    let next = first(3).after(next.expect("the list goes on"));
    let page = is_stuck(bounded, &world, &query, next.clone()).await;
    assert_eq!(page.coverage[&a], stopped);
    is_stuck(copy, &world, &query, next.clone()).await;

    // Either goes past it, and the mailbox itself stays where it stopped.
    let past = next.past_ends();
    let below = || rows(&["b-in", "b-below"]).above();
    let (page, _) = check(bounded, &world, &query, &past, below()).await;
    assert_eq!(page.coverage[&a], stopped);
    let (page, next) = check(copy, &world, &query, &past, below()).await;
    assert_eq!(page.coverage[&a], ends_at("2026-03-11"));
    let next = first(3).after(next.expect("it is not the end"));
    is_stuck(copy, &world, &query, next.clone().past_ends()).await;
    is_stuck(bounded, &world, &query, next.clone()).await;
    // A copy that holds it has the second in order.
    let world = world.whole();
    let crowd = rows(&["t5", "t4", "t3"]).above();
    let (_, next) = check(copy, &world, &query, &next, crowd).await;
    let rest = rows(&["t2", "t1", "a-old"]).above().last();
    let next = first(3).after(next.expect("more"));
    check(copy, &world, &query, &next, rest).await;
}
