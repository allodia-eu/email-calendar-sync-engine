//! A paged list of mail, answered from the store.

use engine_search::{
    AnsweredBy, MailListQuery, PageRequest, QueryPage, Reach, Rest, SourceAnswer, SourceEntry,
    SourceRows, Unavailable, Walk, merge,
};
use engine_store::{HeldMail, MailAfter, MailPlace};

use crate::{ApiError, Engine};

impl Engine {
    /// The page of `query` that `request` asks for, from what this device holds and nothing else:
    /// no server is asked, and the page ends for every mailbox where the first copy does. A list a
    /// person reads is [`list_mail`](Self::list_mail), which goes on from there.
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
    /// - A mailbox held back to a date is listed to that date
    ///   ([`EndsAt`](crate::SourceCoverage::EndsAt)). It may have older mail elsewhere, which
    ///   belongs between the older mail of the others, so those wait for it
    ///   ([`Onward::Elsewhere`](crate::Onward::Elsewhere)).
    /// - A mailbox no sync has finished is [`Unavailable`](crate::SourceCoverage::Unavailable), and
    ///   so are its rows if some are stored: nothing says what is missing between them.
    ///   [`Engine::mailbox_window`] shows such rows meanwhile. This is also so after an update that
    ///   has the store read every account anew, until that sync ends.
    /// - A mailbox the account did not have at its last sync is
    ///   [`NoSuchMailbox`](crate::Unavailable::NoSuchMailbox).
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
pub(super) async fn page<S: MailAfter>(
    store: &S,
    query: &MailListQuery,
    request: &PageRequest,
) -> Result<QueryPage, ApiError> {
    let walk = Walk::resume(query, request)?;
    let held = held(store, query, &walk, request).await?;
    let answers = held.into_iter().map(|held| answer(held, Rest::Elsewhere));
    let answers = query.sources.iter().cloned().zip(answers).collect();
    Ok(merge(query, request, walk, answers))
}

/// What `store` holds of each source of `query`, in their order, from where `walk` stands.
pub(super) async fn held<S: MailAfter>(
    store: &S,
    query: &MailListQuery,
    walk: &Walk,
    request: &PageRequest,
) -> Result<Vec<HeldMail>, ApiError> {
    let limit = usize::try_from(request.limit.get()).unwrap_or(usize::MAX);
    let places = query.sources.iter().map(|source| MailPlace {
        account: source.account.clone(),
        mailbox: source.mailbox.clone(),
        after: walk.after(source).cloned(),
    });
    // One read: a sync that moves a message between two of the mailboxes cannot fall between them.
    Ok(store.mail_after(&places.collect::<Vec<_>>(), limit).await?)
}

/// What the store answers for a mailbox, of which `rest` gives the mail older than the copy.
pub(super) fn answer(held: HeldMail, rest: Rest) -> SourceAnswer {
    match held {
        HeldMail::NoSuchMailbox => SourceAnswer::Unavailable(Unavailable::NoSuchMailbox),
        HeldMail::NotHeld => SourceAnswer::Unavailable(Unavailable::NotHeld),
        HeldMail::Held { rows, more, since } => SourceAnswer::Rows(SourceRows {
            entries: rows
                .into_iter()
                .map(|row| SourceEntry::Row(Box::new(row)))
                .collect(),
            more,
            reach: since.map_or(Reach::Whole, |since| Reach::Since { since, rest }),
            by: AnsweredBy::Store,
            // Counting them would cost the size of the mailbox (`Engine::mailbox_counts_of`).
            total: None,
            unplaced: Vec::new(),
        }),
    }
}

#[cfg(test)]
#[path = "query_reads_tests.rs"]
mod tests;
