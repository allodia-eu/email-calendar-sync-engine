//! A paged list of mail, answered by the servers of the accounts it spans.

use core::num::NonZeroU32;
use std::collections::BTreeMap;

use async_trait::async_trait;
use engine_core::{error::FailureClass, ids::AccountId};
use engine_search::{
    ContinuationError, MailListQuery, MailSource, PageRequest, QueryPage, SourceAnswer,
    Unavailable, Walk, merge,
};
use futures_util::future::join_all;

use crate::{
    Account, AccountInfo, ListPage, ListPlace, ListStart, MailList, MailQueries, ProviderError,
    ProviderResult, TieBound,
};

/// The page of `query` that `request` asks for, read from the servers of `accounts` alone: for a
/// host that keeps no copy of the mail. One that has a store calls `engine_api::Engine::list_mail`,
/// which reads both.
///
/// Every account is asked at once, and once for all of its mailboxes
/// ([`MailQueries::page_after`](crate::MailQueries::page_after)). Nothing is kept between pages, so
/// the next one may be asked of another process.
///
/// An account that fails does not fail the page: its mailboxes are
/// [`Unavailable`](engine_search::SourceCoverage::Unavailable) in it and keep their places. One the
/// list has read before is waited for there, where the failure passes by itself: the page ends for
/// every mailbox at that place, unless the list is past it already. Otherwise the others are listed
/// without it. A list of one account
/// that failed is therefore an empty page that says why. So is a mailbox of an account not in
/// `accounts`, or of one that answers no lists: **only a JMAP account does today**, and a mailbox
/// of any other is [`Unavailable::NotServed`].
///
/// A second in which more messages arrived than `ties` allows for ends the page for every mailbox,
/// and a larger bound goes on from there
/// ([`Rest::Elsewhere`](engine_search::Rest::Elsewhere)). Past one that is over the server's own
/// limit the other mailboxes go on, flagged.
///
/// The page is not one view of the servers: a message moved between two of the mailboxes while they
/// are being read may be found in neither, and is then in no later page.
///
/// # Errors
///
/// Returns a [`ContinuationError`] when the request's continuation does not belong to it. No
/// server has been asked then.
pub async fn query_page(
    accounts: &[&dyn Account],
    query: &MailListQuery,
    request: &PageRequest,
    ties: TieBound,
) -> Result<QueryPage, ContinuationError> {
    let walk = Walk::resume(query, request)?;
    let sources = query.sources.iter();
    let places = sources.map(|source| (source.clone(), walk.start(source).clone()));
    let answers = ask_servers(accounts, places.collect(), request, ties).await;
    Ok(merge(query, request, walk, answers))
}

/// The rows of each of `places` from there on, enough for the page `request` asks for: what a page
/// is [merged](merge) from, for whoever has other rows to merge them with. Every account is asked
/// at once and once, and one that fails or answers no lists says so for each of its mailboxes.
pub async fn ask_servers(
    accounts: &[&dyn Account],
    places: BTreeMap<MailSource, ListStart>,
    request: &PageRequest,
    ties: TieBound,
) -> BTreeMap<MailSource, SourceAnswer> {
    let mut of_accounts: BTreeMap<AccountId, Vec<ListPlace>> = BTreeMap::new();
    for (source, start) in places {
        let mailbox = source.mailbox;
        let places = of_accounts.entry(source.account).or_default();
        places.push(ListPlace { mailbox, start });
    }
    let ask = async |(account, places): (AccountId, Vec<ListPlace>)| {
        let answers = match mail_queries_of(accounts, &account) {
            None => {
                let not_served = SourceAnswer::Unavailable(Unavailable::NotServed);
                vec![not_served; places.len()]
            }
            Some(queries) => {
                let answers = queries.page_after(&places, request.limit, ties).await;
                if answers.len() == places.len() {
                    let answers = answers.into_iter();
                    answers
                        .map(|answer| answer.unwrap_or_else(|error| failed(&error)))
                        .collect()
                } else {
                    // Which place an answer is for cannot be told, so none of them is used.
                    let error = "the adapter did not answer for each mailbox it was asked for";
                    vec![failed(&ProviderError::permanent(error)); places.len()]
                }
            }
        };
        let sources = places
            .into_iter()
            .map(move |place| MailSource::new(account.clone(), place.mailbox));
        sources.zip(answers).collect::<Vec<_>>()
    };
    let answers = join_all(of_accounts.into_iter().map(ask)).await;
    answers.into_iter().flatten().collect()
}

/// What answers lists for `account` among `accounts`, if one of them does.
#[must_use]
pub fn mail_queries_of<'a>(
    accounts: &'a [&dyn Account],
    account: &AccountId,
) -> Option<&'a dyn MailQueries> {
    let mut accounts = accounts.iter();
    let of_it = accounts.find(|candidate| candidate.info().account == *account)?;
    of_it.mail_queries()
}

fn failed(error: &ProviderError) -> SourceAnswer {
    SourceAnswer::Unavailable(Unavailable::Failed {
        class: error.class(),
        retry_after: error.retry_after(),
    })
}

/// An account whose server answers lists and cannot be reached now, for a host that has no
/// connection to put in its place: at a start with no network, say.
///
/// A list treats an account it is not given as one no server lists, and goes on without the mail
/// the store cannot vouch for. Given this, it waits for that mail, where `class` passes by itself
/// ([`FailureClass::is_retryable`]), and otherwise names it as what somebody has to see to
/// ([`Rest::Failed`](engine_search::Rest::Failed)). It is for a JMAP account, since a server that
/// answers no lists is not waited for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotConnected {
    account: AccountId,
    class: FailureClass,
}

impl NotConnected {
    /// `account`, whose last attempt to connect failed with `class`.
    #[must_use]
    pub fn new(account: AccountId, class: FailureClass) -> Self {
        Self { account, class }
    }

    fn error(&self) -> ProviderError {
        ProviderError::new(self.class, "the account is not connected")
    }
}

impl Account for NotConnected {
    fn info(&self) -> AccountInfo {
        AccountInfo {
            account: self.account.clone(),
        }
    }

    fn mail_queries(&self) -> Option<&dyn MailQueries> {
        Some(self)
    }
}

#[async_trait]
impl MailQueries for NotConnected {
    async fn page(&self, _: &MailList, _: u32, _: u32) -> ProviderResult<ListPage> {
        Err(self.error())
    }

    async fn page_after(
        &self,
        places: &[ListPlace],
        _: NonZeroU32,
        _: TieBound,
    ) -> Vec<ProviderResult<SourceAnswer>> {
        places.iter().map(|_| Err(self.error())).collect()
    }
}

#[cfg(test)]
#[path = "query_page_tests.rs"]
mod tests;
