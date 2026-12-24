//! What every answerer of a [`MailListQuery`] must do, checked the same way for each (the
//! `conformance` feature, for tests only).
//!
//! An answerer under test is a function from a [`World`] to a page, which builds what it answers
//! from anew each time it is called. The pages expected are written out from the rule in
//! [`ListOrder::NewestFirst`](crate::ListOrder::NewestFirst), never computed by the code that
//! orders or cuts a list, so an answerer is held to the rule and not to another answerer.
//!
//! - [`run_all`] is every answerer's;
//! - [`run_copy`] is for a store that holds a mailbox back to a date, with whoever has the rest;
//! - [`run_bounded`] is for a server whose messages of one second are read up to a bound;
//! - [`run_store_and_servers`] is for a list read from such a store and the servers together, where
//!   not every account has a server that lists it or one that can be reached.
//!
//! The checks panic on failure: they are assertions for a test.

use crate::{
    Authority, Continuation, ContinuationError, MailListQuery, Onward, PageRequest, QueryPage,
    SourceCoverage,
};

mod cases;
mod changes;
mod handover;
mod mailboxes;
mod store_and_servers;
mod world;

pub use handover::{run_bounded, run_copy};
pub use store_and_servers::run_store_and_servers;
pub use world::{MAILBOXES, Mail, World};

/// What an answerer under test gives: a page, or a continuation it refused.
pub type Answer = Result<QueryPage, ContinuationError>;

/// Runs every case an answerer must pass. Returns how many there were.
///
/// # Panics
///
/// When `answer` does not answer as the rule says.
pub async fn run_all<F>(answer: F) -> usize
where
    F: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    cases::pages_of_two_and_of_fifty(&answer).await;
    cases::a_long_list_read_fifty_at_a_time(&answer).await;
    cases::the_row_a_page_ended_at_goes(&answer).await;
    cases::mail_arrives_between_two_pages(&answer).await;
    cases::two_accounts_take_turns(&answer).await;
    cases::two_mailboxes_of_one_account(&answer).await;
    cases::an_account_comes_back(&answer).await;
    cases::an_account_comes_back_with_pages_of_newer_mail(&answer).await;
    cases::a_continuation_of_something_else(&answer).await;
    mailboxes::a_message_is_moved_between_two_pages(&answer).await;
    mailboxes::a_message_is_moved_within_the_second_a_page_ended_in(&answer).await;
    mailboxes::a_mailbox_comes_back_with_mail_already_given(&answer).await;
    mailboxes::a_message_moved_to_a_mailbox_that_was_away_is_flagged(&answer).await;
    mailboxes::a_mailbox_the_account_does_not_have(&answer).await;
    mailboxes::a_message_without_an_arrival(&answer).await;
    15
}

/// What a page is expected to be.
#[derive(Default)]
struct Expected {
    keys: &'static [&'static str],
    reaches_above: bool,
    /// Whether the list ends here.
    last: bool,
}

fn rows(keys: &'static [&'static str]) -> Expected {
    Expected {
        keys,
        ..Expected::default()
    }
}

impl Expected {
    fn above(mut self) -> Self {
        self.reaches_above = true;
        self
    }

    fn last(mut self) -> Self {
        self.last = true;
        self
    }
}

/// Asks for one page and checks it, giving what asks for the next.
async fn check<F>(
    answer: &F,
    world: &World,
    query: &MailListQuery,
    request: &PageRequest,
    expected: Expected,
) -> (QueryPage, Option<Continuation>)
where
    F: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let page = answer(world, query, request).await.expect("a page");
    assert_eq!(keys(&page), expected.keys);
    let owners = world::owners(world);
    for row in &page.rows {
        assert_eq!(row.account.as_str(), owners[row.mail.key.as_str()]);
    }
    assert_eq!(
        page.reaches_above, expected.reaches_above,
        "reaching above at {:?}",
        expected.keys
    );
    assert_eq!(page.unreadable, []);
    assert_eq!(page.next.is_none(), page.onward == Onward::Ended);
    assert_eq!(
        page.next.is_none(),
        expected.last,
        "the end at {:?}",
        expected.keys
    );
    // The continuation goes on as the string a host keeps.
    let next = page
        .next
        .as_ref()
        .map(|next| Continuation::new(next.as_str()));
    (page, next)
}

/// Reads `pages` one after another from where `request` says, giving the last.
async fn walk<F, const N: usize>(
    answer: &F,
    world: &World,
    query: &MailListQuery,
    mut request: PageRequest,
    pages: [Expected; N],
) -> QueryPage
where
    F: AsyncFn(&World, &MailListQuery, &PageRequest) -> Answer,
{
    let mut read = None;
    for expected in pages {
        let (page, next) = check(answer, world, query, &request, expected).await;
        request.continuation = next;
        read = Some(page);
    }
    read.expect("at least one page")
}

fn keys(page: &QueryPage) -> Vec<&str> {
    page.rows.iter().map(|row| row.mail.key.as_str()).collect()
}

fn is_unavailable(coverage: SourceCoverage) -> bool {
    matches!(coverage, SourceCoverage::Unavailable(_))
}

/// The authority the suite reads under when a case is about it.
fn authority() -> Authority {
    Authority::new("generation 7")
}
