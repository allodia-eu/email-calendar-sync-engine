//! A paged list of mail, answered from the store.

use engine_search::{
    MailListQuery, PageRequest, QueryPage, Reach, SourceAnswer, SourceEntry, SourceRows,
    Unavailable, Walk, merge,
};
use engine_store::{HeldMail, MailAfter, MailPlace};

use crate::{ApiError, Engine};

impl Engine {
    /// The page of `query` that `request` asks for, from what this device holds.
    ///
    /// The list is one order over every mailbox it spans, and a page is asked for by the
    /// [`QueryPage::next`] of the one before. That names a place in the list and not a row count
    /// or a message, so a sync, a delete, a move between the mailboxes or a restart between two
    /// pages neither repeats a row nor skips one. [`QueryPage::reaches_above`] flags the pages that
    /// may be an exception and says what they can do. A page is one view of the store, and reads up
    /// to `limit` rows of **each** mailbox, however far down.
    ///
    /// The store speaks for what its syncs have finished ([`QueryPage::coverage`]):
    ///
    /// - A mailbox held back to a date is listed to that date, and there the page ends for every
    ///   mailbox of the list: [`EndsAt`](crate::SourceCoverage::EndsAt) says which one ended. The
    ///   same continuation, asked of the accounts' servers ([`query_page`](crate::query_page)),
    ///   goes on from there. **Only JMAP answers from a server today**: for any other account the
    ///   store is all there is, and the older mail it holds of the other mailboxes is given to a
    ///   request that goes [past ends](PageRequest::past_ends).
    /// - A mailbox no sync has finished is [`Unavailable`](crate::SourceCoverage::Unavailable), and
    ///   so are its rows if some are stored: nothing says what is missing between them.
    ///   [`Engine::mailbox_window`] shows such rows meanwhile. This is also so after an update that
    ///   has the store read every account anew, until that sync ends.
    /// - A mailbox the account did not have at its last sync is
    ///   [`NoSuchMailbox`](crate::Unavailable::NoSuchMailbox).
    ///
    /// [`QueryPage::onward`] says whether the store, a server or nobody has the next page.
    ///
    /// What it says is as good as the sync beneath it. Two cases are known in which a mailbox lacks
    /// mail the page claims to cover: an IMAP first sync that is still running, which records its
    /// whole depth from its first page; and a message older than an account's window, moved on a
    /// JMAP server into a mailbox held further back, which the sync that hears of it does not
    /// fetch.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Continuation`] when the request's continuation belongs to another
    /// list, before the store is read, and [`ApiError::Store`] on a backend failure.
    pub async fn query_mail(
        &self,
        query: &MailListQuery,
        request: &PageRequest,
    ) -> Result<QueryPage, ApiError> {
        page(&self.store, query, request).await
    }
}

/// The page of `query` that `request` asks for, from `store`.
async fn page<S: MailAfter>(
    store: &S,
    query: &MailListQuery,
    request: &PageRequest,
) -> Result<QueryPage, ApiError> {
    let walk = Walk::resume(query, request)?;
    let limit = usize::try_from(request.limit.get()).unwrap_or(usize::MAX);
    let places = query.sources.iter().map(|source| MailPlace {
        account: source.account.clone(),
        mailbox: source.mailbox.clone(),
        after: walk.after(source).cloned(),
    });
    // One read: a sync that moves a message between two of the mailboxes cannot fall between them.
    let held = store.mail_after(&places.collect::<Vec<_>>(), limit).await?;
    let answers = held.into_iter().map(answer);
    let answers = query.sources.iter().cloned().zip(answers).collect();
    Ok(merge(query, request, walk, answers))
}

fn answer(held: HeldMail) -> SourceAnswer {
    match held {
        HeldMail::NoSuchMailbox => SourceAnswer::Unavailable(Unavailable::NoSuchMailbox),
        HeldMail::NotHeld => SourceAnswer::Unavailable(Unavailable::NotHeld),
        HeldMail::Held { rows, more, since } => SourceAnswer::Rows(SourceRows {
            entries: rows
                .into_iter()
                .map(|row| SourceEntry::Row(Box::new(row)))
                .collect(),
            more,
            reach: since.map_or(Reach::Whole, Reach::Since),
            // Counting them would cost the size of the mailbox (`Engine::mailbox_counts_of`).
            total: None,
            unplaced: Vec::new(),
        }),
    }
}

#[cfg(test)]
#[path = "query_reads_tests.rs"]
mod tests;
