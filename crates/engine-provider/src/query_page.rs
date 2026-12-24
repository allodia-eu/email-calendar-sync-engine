//! A paged list of mail, answered by the servers of the accounts it spans.

use engine_search::{
    ContinuationError, MailListQuery, MailSource, PageRequest, QueryPage, SourceAnswer,
    Unavailable, Walk, merge,
};
use futures_util::future::join_all;

use crate::{Account, ProviderError, TieBound};

/// The page of `query` that `request` asks for, read from the servers of `accounts`.
///
/// Every mailbox is asked at once, each through its account's
/// [`MailQueries::page_after`](crate::MailQueries::page_after). Nothing is kept between pages, so
/// the next one may be asked of another process, or of a store that holds the same accounts.
///
/// An account that fails does not fail the page: its mailboxes are
/// [`Unavailable`](engine_search::SourceCoverage::Unavailable) in it and keep their places, and so
/// is a mailbox of an account not in `accounts`, or of one that answers no lists. A list of one
/// account that failed is therefore an empty page that says why. **Only a JMAP account answers
/// lists today**: a mailbox of any other is [`Unavailable::NotServed`], and what a store holds of
/// it is read there, past the end of what the others have if need be
/// ([`PageRequest::past_ends`]).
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
    let ask = async |source: &MailSource| {
        let queries = accounts
            .iter()
            .find(|account| account.info().account == source.account)
            .and_then(|account| account.mail_queries());
        let Some(queries) = queries else {
            return SourceAnswer::Unavailable(Unavailable::NotServed);
        };
        queries
            .page_after(&source.mailbox, walk.after(source), request.limit, ties)
            .await
            .unwrap_or_else(|error| SourceAnswer::Unavailable(failed(&error)))
    };
    let answers = join_all(query.sources.iter().map(ask)).await;
    let answers = query.sources.iter().cloned().zip(answers).collect();
    Ok(merge(query, request, walk, answers))
}

fn failed(error: &ProviderError) -> Unavailable {
    Unavailable::Failed {
        class: error.class(),
        retry_after: error.retry_after(),
    }
}
