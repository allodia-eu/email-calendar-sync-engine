//! A paged list of mail, answered from the store.

use std::collections::BTreeMap;

use engine_search::{
    MailListQuery, PageRequest, QueryPage, Reach, SourceAnswer, SourceEntry, SourceRows,
    Unavailable, Walk, merge,
};
use engine_store::{HeldMail, MailAfter};

use crate::{ApiError, Engine};

impl Engine {
    /// The page of `query` that `request` asks for, from what this device holds.
    ///
    /// The list is one order over every mailbox it spans, and a page is asked for by the
    /// [`QueryPage::next`] of the one before. That names a place in the list and not a row count
    /// or a message, so a sync, a delete or a restart between two pages neither repeats a row nor
    /// skips one. It costs the rows of the page, however far down.
    ///
    /// The store speaks for what its syncs have finished ([`QueryPage::coverage`]):
    ///
    /// - A mailbox held back to a date is listed to that date and then
    ///   [`EndsAt`](crate::SourceCoverage::EndsAt) says so. The same continuation, asked of the
    ///   account's server ([`engine_provider::query_page`]), goes on from there.
    /// - A mailbox no sync has finished is [`Unavailable`](crate::SourceCoverage::Unavailable), and
    ///   so are its rows if some are stored: nothing says what is missing between them.
    ///   [`Engine::mailbox_window`] shows such rows meanwhile. This is also so after an update that
    ///   has the store read every account anew, until that sync ends.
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
    let mut answers = BTreeMap::new();
    for source in &query.sources {
        let after = walk.after(source);
        let held = store
            .mail_after(&source.account, &source.mailbox, after, limit)
            .await?;
        answers.insert(source.clone(), answer(held));
    }
    Ok(merge(query, request, walk, answers))
}

fn answer(held: HeldMail) -> SourceAnswer {
    match held {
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
