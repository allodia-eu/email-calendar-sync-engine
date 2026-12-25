//! Deciding a window's or a band's messages from each one's own `INTERNALDATE`, in a mailbox above
//! the server's message limit ([`Connection::list_counted`]).
//!
//! A search there may be cut without a word: Yahoo answers with the newest matches up to its limit
//! (`docs/spec-deviations.md`, YAHOO-12). The dates are read in parts the limit allows:
//!
//! - With `PARTIAL` (RFC 9394), `UID FETCH <low>:* … (PARTIAL 1:<limit>)` returns the next `limit`
//!   messages, so the pages number the messages, not the UIDs.
//! - Without it they are UID spans of the limit's width, which on a mailbox whose UIDs run far past
//!   its message count costs a command per span.
//!
//! A message the server leaves out is missing from the count ([`crate::whole`]).

use std::collections::BTreeSet;

use tokio::io::{AsyncRead, AsyncWrite};

use crate::{
    capability::Extension,
    error::ImapResult,
    message_limit::{cut_off, says_cut_off},
    parse::{self, FetchRow},
    resync::range_sets,
    transport::Connection,
    transport_search::DatedSearch,
};

/// What is read of each message: its date.
const DATE_ITEMS: &str = "UID INTERNALDATE";

/// The dates read so far, as what they decide.
pub(crate) struct Dates<'a> {
    search: DatedSearch<'a>,
    /// Every message found.
    pub(crate) dated: BTreeSet<u32>,
    /// Those of them the search names.
    pub(crate) named: BTreeSet<u32>,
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
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send> Connection<S> {
    /// The messages of the open mailbox that `search` names, by each one's own date.
    ///
    /// # Errors
    ///
    /// Those of the commands.
    pub(crate) async fn uid_search_by_date<'s>(
        &mut self,
        search: DatedSearch<'s>,
    ) -> ImapResult<Dates<'s>> {
        let mut dates = Dates::new(search);
        // Nothing to page through where the mailbox does not say how far it goes.
        let end = self.known_uid_next().await?.unwrap_or(1);
        let limit = self.negotiated.message_limit().unwrap_or(usize::MAX);
        if self.negotiated.has(Extension::Partial) {
            self.page_dates(&mut dates, end, limit).await?;
        } else {
            for span in range_sets(1, end, limit) {
                if self.holds_no_other_than(&dates.dated) {
                    break;
                }
                for row in self.uid_fetch(&span, DATE_ITEMS).await? {
                    dates.take(&row);
                }
            }
        }
        for uid in core::mem::take(&mut dates.undated) {
            if dates.dated.insert(uid) && search.names(uid, None) {
                dates.named.insert(uid);
            }
        }
        Ok(dates)
    }

    /// Every message's date, `limit` messages per `PARTIAL` page, each page starting above the
    /// last message of the one before.
    ///
    /// A page is not the last for being short: a message expunged as it was read leaves one too
    /// few. Paging ends once every message has a date, at `UIDNEXT`, or with a page that has none.
    async fn page_dates(
        &mut self,
        dates: &mut Dates<'_>,
        end: u32,
        limit: usize,
    ) -> ImapResult<()> {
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
