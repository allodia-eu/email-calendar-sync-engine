//! Deciding a search from each message's own `INTERNALDATE`, where the server's search may not
//! name every match ([`crate::transport_search`]).
//!
//! The dates are read in the way that bounds each answer:
//!
//! - Under a message limit with `PARTIAL` (RFC 9394), `UID FETCH <low>:* … (PARTIAL 1:<limit>)`
//!   returns the next `limit` messages, so the pages number the messages, not the UIDs.
//! - Under a limit without it they are UID spans of the limit's width, which on a mailbox whose
//!   UIDs run far past its message count costs a command per span.
//! - Without a limit it is one command, each row dropped once its date is judged.
//!
//! **A row the server leaves out is not taken for a message that is gone.** The dates are all of
//! them when they number what the mailbox held when it was opened
//! ([`holds_no_other_than`](Connection::holds_no_other_than)). Short of that, a message was
//! expunged meanwhile or the server left one out. Without a limit `UID SEARCH ALL` says which there
//! are, and one it names that gave no date is in the window, as any message of an unknown date is
//! ([`DatedSearch::names`]). Under a limit no search can say, so the mailbox is opened again and
//! its dates read once more. Where that is short too, or no search answers whole, the
//! [`Listing`] says that it is not whole.

use std::collections::BTreeSet;

use tokio::io::{AsyncRead, AsyncWrite};

use crate::{
    capability::Extension,
    error::{ImapError, ImapResult},
    message_limit::{cut_off, says_cut_off},
    parse::{self, FetchRow},
    transport::Connection,
    transport_search::{DatedSearch, Listing},
};

/// What is read of each message: its date.
const DATE_ITEMS: &str = "UID INTERNALDATE";

/// The dates read so far, as what they decide.
struct Dates<'a> {
    search: DatedSearch<'a>,
    /// Every message that gave a date.
    dated: BTreeSet<u32>,
    /// Those of them the search names.
    named: BTreeSet<u32>,
    /// Every message a row named without a date: another client changed it, or the server cannot
    /// say when it arrived.
    undated: BTreeSet<u32>,
}

impl<'a> Dates<'a> {
    fn new(search: DatedSearch<'a>) -> Self {
        Self {
            search,
            dated: BTreeSet::new(),
            named: BTreeSet::new(),
            undated: BTreeSet::new(),
        }
    }

    fn take(&mut self, row: &FetchRow) {
        let Some(date) = row.internal_date.as_deref() else {
            self.undated.insert(row.uid);
            return;
        };
        self.dated.insert(row.uid);
        if self.search.names(row.uid, Some(date)) {
            self.named.insert(row.uid);
        }
    }

    /// Judges `uids` that gave no date.
    fn without_date(&mut self, uids: impl IntoIterator<Item = u32>) {
        for uid in uids {
            if self.dated.insert(uid) && self.search.names(uid, None) {
                self.named.insert(uid);
            }
        }
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send> Connection<S> {
    /// The messages of the open mailbox that `search` names, by each one's own date.
    ///
    /// # Errors
    ///
    /// Those of the commands.
    pub(crate) async fn uid_search_by_date(
        &mut self,
        search: DatedSearch<'_>,
    ) -> ImapResult<Listing> {
        let limit = self.negotiated.message_limit();
        let mut uids = BTreeSet::new();
        for again in [false, true] {
            if again {
                self.reopen().await?;
            }
            let mut dates = Dates::new(search);
            match limit {
                None => self.stream_dates(&mut dates).await?,
                Some(limit) if self.negotiated.has(Extension::Partial) => {
                    self.page_dates(&mut dates, limit).await?;
                }
                Some(limit) => {
                    for span in uid_spans(self.open_uid_next().await?, limit) {
                        if self.holds_no_other_than(&dates.dated) {
                            break;
                        }
                        for row in self.uid_fetch(&span, DATE_ITEMS).await? {
                            dates.take(&row);
                        }
                    }
                }
            }
            let undated = core::mem::take(&mut dates.undated);
            dates.without_date(undated);
            let mut whole = self.holds_no_other_than(&dates.dated);
            if !whole && limit.is_none() {
                whole = self.name_undated(&mut dates).await?;
            }
            uids.append(&mut dates.named);
            if whole || limit.is_none() {
                return Ok(Listing { uids, whole });
            }
        }
        Ok(Listing { uids, whole: false })
    }

    /// Judges the messages that gave no date and that `UID SEARCH ALL` names, and answers whether
    /// it named every one.
    async fn name_undated(&mut self, dates: &mut Dates<'_>) -> ImapResult<bool> {
        let all = match self.ask_search("ALL").await {
            Ok(all) => all,
            Err(ImapError::No(_) | ImapError::Bad(_)) => return Ok(false),
            Err(err) => return Err(err),
        };
        dates.without_date(all.found.uids);
        Ok(all.found.whole && !all.cut && (all.found.answered || self.none_meets("ALL").await?))
    }

    /// Every message's date, in one command.
    async fn stream_dates(&mut self, dates: &mut Dates<'_>) -> ImapResult<()> {
        let newest = self.open_uid_next().await?.saturating_sub(1);
        if newest == 0 {
            return Ok(());
        }
        self.uid_fetch_stream_start(&format!("1:{newest}"), DATE_ITEMS)
            .await?;
        while let Some(row) = self.next_fetch_row().await? {
            dates.take(&row);
        }
        Ok(())
    }

    /// Every message's date, `limit` messages per `PARTIAL` page, each page starting above the
    /// last message of the one before.
    ///
    /// A page is not the last for being short: a message expunged as it was read leaves one too
    /// few. Paging ends once every message has a date, at `UIDNEXT`, or with a page that has none.
    async fn page_dates(&mut self, dates: &mut Dates<'_>, limit: usize) -> ImapResult<()> {
        let end = self.open_uid_next().await?;
        let mut low = 1u32;
        while low < end && !self.holds_no_other_than(&dates.dated) {
            let response = self
                .command(&format!(
                    "UID FETCH {low}:* ({DATE_ITEMS}) (PARTIAL 1:{limit})"
                ))
                .await?;
            self.check_numbering(response.untagged())?;
            // `n:*` past the highest UID names the highest message instead (RFC 9051 §6.4.8),
            // which an earlier page already returned.
            let mut page = BTreeSet::new();
            for row in parse::parse_fetch(response.untagged())? {
                if row.uid >= low && row.internal_date.is_some() {
                    page.insert(row.uid);
                }
                dates.take(&row);
            }
            // The set names more than the limit and the page does not, so only a short page was
            // cut.
            if page.len() < limit && says_cut_off(&response) {
                return Err(cut_off());
            }
            // The page is the `limit` lowest. A row above them is of a message the server spoke of
            // unasked, and going on from there would skip all that lies between.
            let Some(&last) = page.iter().take(limit).next_back() else {
                break;
            };
            low = last.saturating_add(1);
        }
        Ok(())
    }
}

/// `1..uid_next` as UID spans of at most `limit` UIDs each, so a `FETCH` over one names at
/// most `limit` messages however densely the UIDs are used.
fn uid_spans(uid_next: u32, limit: usize) -> Vec<String> {
    crate::resync::range_sets(1, uid_next, limit.max(1))
}

#[cfg(test)]
#[path = "transport_dates_tests.rs"]
mod tests;
