//! The cases of [`run_all`](super::run_all) about several mailboxes, and about what a mailbox
//! or a message may lack.

use super::{
    Answer, World, check, is_unavailable, keys, rows, walk,
    world::{first, fortnight, inboxes, mailboxes_of_a, source},
};
use crate::{MailListQuery, PageRequest, SourceCoverage, Unavailable};

/// Mail of the inbox, and in the archive one older than what a first page of two comes to.
fn inbox_and_archive() -> World {
    World::default()
        .with(
            "a",
            &[
                ("i7", "2026-03-07T09:00:00Z"),
                ("i9", "2026-03-09T09:00:00Z"),
                ("e5", "2026-03-05T09:00:00Z"),
                ("i6", "2026-03-06T09:00:00Z"),
                ("i8", "2026-03-08T09:00:00Z"),
            ],
        )
        .filed("e5", &["archive"])
}

/// A message is moved to the other mailbox of the list between two pages, one that was given and
/// one that was not. Each is one row, although the first page took nothing from that mailbox.
pub(super) async fn a_message_is_moved_between_two_pages<F>(answer: &F)
where
    F: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let query = mailboxes_of_a(&["inbox", "archive"]);
    let world = inbox_and_archive();
    let (_, next) = check(answer, &world, &query, &first(2), rows(&["i9", "i8"])).await;
    let world = world.filed("i9", &["archive"]).filed("i7", &["archive"]);
    walk(
        answer,
        &world,
        &query,
        first(2).after(next.expect("more")),
        [rows(&["i7", "i6"]), rows(&["e5"]).last()],
    )
    .await;
}

/// The same with messages of the instant a page ended at, beside another account's.
pub(super) async fn a_message_is_moved_within_the_second_a_page_ended_in<F>(answer: &F)
where
    F: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let query = MailListQuery::newest([
        source("a", "archive"),
        source("a", "inbox"),
        source("b", "inbox"),
    ]);
    let noon = "2026-03-10T12:00:00Z";
    let mail = [("k1", noon), ("k3", noon), ("k2", noon)];
    let world = World::default().with("a", &mail);
    let (_, next) = check(answer, &world, &query, &first(2), rows(&["k3", "k2"])).await;
    let world = world
        .filed("k2", &["archive"])
        .filed("k1", &["archive"])
        .with("b", &[("b0", noon)]);
    walk(
        answer,
        &world,
        &query,
        first(2).after(next.expect("more")),
        [rows(&["k1", "b0"]).last()],
    )
    .await;
}

/// One message is in two mailboxes, one of which could not be read for a page. It was given
/// through the other, and is not given again.
pub(super) async fn a_mailbox_comes_back_with_mail_already_given<F>(answer: &F)
where
    F: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let query = mailboxes_of_a(&["inbox", "project"]);
    let world = fortnight()
        .filed("m02", &["inbox", "project"])
        .filed("m05", &["project"])
        .filed("m06", &["project", "inbox"]);
    let without = world.clone().with_away("a", "project");
    let (page, next) = check(
        answer,
        &without,
        &query,
        &first(3),
        rows(&["m01", "m02", "m04"]),
    )
    .await;
    assert!(is_unavailable(page.coverage[&source("a", "project")]));
    walk(
        answer,
        &world,
        &query,
        first(2).after(next.clone().expect("more")),
        [
            // `m02` is passed by, which makes the page short, and `m05` belongs above `m04`.
            rows(&["m05"]).above(),
            // The project is read from `m05` to `m04` here, although it has nothing there.
            rows(&["m03", "m06"]).above(),
            rows(&["m07", "m08"]),
        ],
    )
    .await;
    // A page that only passed it by is flagged too, and is not the last.
    let one = first(1).after(next.expect("more"));
    let (page, next) = check(answer, &world, &query, &one, rows(&[]).above()).await;
    assert!(page.more());
    let one = first(1).after(next.expect("more"));
    check(answer, &world, &query, &one, rows(&["m05"]).above()).await;
}

/// What the places cannot tell is said to the reader. A message moved out of a mailbox that was
/// read into one that was not comes again, and one moved the other way does not come: the page
/// that reads the mailbox that was away is flagged for either.
pub(super) async fn a_message_moved_to_a_mailbox_that_was_away_is_flagged<F>(answer: &F)
where
    F: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let query = mailboxes_of_a(&["inbox", "archive"]);
    let world = inbox_and_archive();
    let without = world.clone().with_away("a", "archive");
    let (_, next) = check(answer, &without, &query, &first(2), rows(&["i9", "i8"])).await;
    let missed = world.clone().with("a", &[("a9", "2026-03-09T12:00:00Z")]);
    let second = first(2).after(next.clone().expect("more"));
    check(
        answer,
        &missed,
        &query,
        &second,
        rows(&["i7", "i6"]).above(),
    )
    .await;
    // The very last one given stands where the list has got to, and not above it.
    let last_moved = world.clone().filed("i8", &["archive"]);
    let second = first(2).after(next.clone().expect("more"));
    check(
        answer,
        &last_moved,
        &query,
        &second,
        rows(&["i8", "i7"]).above(),
    )
    .await;
    let world = world.filed("i9", &["archive"]);
    walk(
        answer,
        &world,
        &query,
        first(2).after(next.expect("more")),
        [rows(&["i9", "i7"]).above(), rows(&["i6", "e5"]).last()],
    )
    .await;
}

/// A mailbox the account does not have is said to be missing, and the others are listed.
pub(super) async fn a_mailbox_the_account_does_not_have<F>(answer: &F)
where
    F: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let query = mailboxes_of_a(&["gone", "inbox", "project"]);
    let (page, _) = check(
        answer,
        &fortnight(),
        &query,
        &first(2),
        rows(&["m01", "m02"]),
    )
    .await;
    let missing = SourceCoverage::Unavailable(Unavailable::NoSuchMailbox);
    assert_eq!(page.coverage[&source("a", "gone")], missing);
    let empty = page.coverage[&source("a", "project")];
    assert_eq!(empty, SourceCoverage::Whole, "a mailbox with no mail");
}

/// A message the server gives no arrival for is not lost without a word: a store lists it by when
/// it first held it, and a server's list names it. The rest are where they were.
pub(super) async fn a_message_without_an_arrival<F>(answer: &F)
where
    F: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let world = fortnight().undated("m07");
    let mut request = first(4);
    let (mut listed, mut named) = (Vec::new(), 0);
    for _ in 0..5 {
        let page = answer(&world, &inboxes(&["a"]), &request)
            .await
            .expect("a page");
        listed.extend(keys(&page).into_iter().map(str::to_owned));
        named += page.unreadable.len();
        request.continuation = page.next;
        if request.continuation.is_none() {
            break;
        }
    }
    assert_eq!(request.continuation, None);
    let once = listed.iter().filter(|key| *key == "m07").count();
    assert!(once == 1 || (once == 0 && named > 0), "{listed:?}");
    listed.retain(|key| key != "m07");
    let rest = [
        "m01", "m02", "m05", "m04", "m03", "m06", "m08", "m09", "m10", "m11", "m12", "m14",
    ];
    assert_eq!(listed, rest);
}
