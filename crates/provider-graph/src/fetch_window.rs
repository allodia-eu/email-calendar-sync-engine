//! What a filtered delta may have left out of a sync window.
//!
//! Microsoft documents that a message delta under a `$filter` "returns only up to 5,000 messages"
//! (<https://learn.microsoft.com/en-us/graph/delta-query-messages>), and an answer cut there does
//! not say so. The plain `/messages` collection has no such limit, so [`WindowListing`] reads the
//! window from it where the delta ended near the cap ([`may_be_capped`]).
//!
//! It asks for each page by date and does not follow `@odata.nextLink`. That link counts messages
//! (`$skip`), so one deleted while the window is read would move another past the reader, and the
//! store would remove it as absent.

use core::time::Duration;

use engine_core::{
    ids::MailboxId,
    mail::Message,
    time::{CalendarDate, UtcDateTime},
};

use super::{MAX_DELTA_PAGE, NEWEST_FIRST, Reading, odata_link, since_filter, value_array};
use crate::{
    error::GraphError,
    normalize::{MESSAGE_EXPAND, message_from_json, message_select},
    transport::GraphClient,
};

/// The most messages Microsoft documents for a message delta under a `$filter`.
const FILTERED_DELTA_CAP: usize = 5_000;

/// The most messages a page of `/messages` holds
/// (<https://learn.microsoft.com/en-us/graph/api/user-list-messages>).
const MAX_LIST_PAGE: usize = 1_000;

/// Whether a filtered delta that listed `listed` messages may have been cut at the cap.
///
/// "Up to" leaves room for a server that stops at the end of a page, so a page's worth either side
/// of the cap counts. An answer longer than that was not cut at the cap: Exchange Online has
/// answered a filtered delta with 23,124 messages, all its window held (`graph.md`).
pub(crate) fn may_be_capped(listed: usize) -> bool {
    listed.abs_diff(FILTERED_DELTA_CAP) <= MAX_DELTA_PAGE
}

/// One page of a [`WindowListing`]: its messages, and what is known of the rest.
#[derive(Debug)]
pub(crate) struct WindowPage {
    pub(crate) messages: Vec<Message>,
    pub(crate) rest: Rest,
}

/// What follows a [`WindowPage`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rest {
    /// More pages.
    More,
    /// Nothing: the pages have named every message in the window.
    Nothing,
    /// Messages no page can reach: the answer was not in order, or one second holds more than a
    /// page.
    Unreachable,
}

/// Reads every message of a folder received on or after a date, newest first.
#[derive(Debug)]
pub(crate) struct WindowListing<'a> {
    client: &'a GraphClient,
    folder: &'a MailboxId,
    floor: CalendarDate,
    reading: Reading<'a>,
    page_size: usize,
    /// Every message received at this instant or later has been listed.
    before: Option<UtcDateTime>,
}

impl<'a> WindowListing<'a> {
    pub(crate) fn new(
        client: &'a GraphClient,
        folder: &'a MailboxId,
        floor: CalendarDate,
        reading: Reading<'a>,
        page_size: usize,
    ) -> Self {
        Self {
            client,
            folder,
            floor,
            reading,
            page_size,
            before: None,
        }
    }

    /// The next page. Messages of the second the last page ended in are listed again.
    pub(crate) async fn next(&mut self) -> Result<WindowPage, GraphError> {
        let mut top = self.page_size;
        loop {
            let doc = self.client.get(&self.url(top)).await?;
            let messages = value_array(&doc, "messages")?
                .iter()
                .map(|entry| message_from_json(entry, self.reading.names))
                .collect::<Result<Vec<_>, _>>()?;
            let rest = if odata_link(&doc, "@odata.nextLink").is_none() {
                Rest::Nothing
            } else if let Some(before) = self.listed_down_to(&messages) {
                self.before = Some(before);
                Rest::More
            } else if top < MAX_LIST_PAGE {
                top = MAX_LIST_PAGE;
                continue;
            } else {
                Rest::Unreachable
            };
            return Ok(WindowPage { messages, rest });
        }
    }

    /// The instant from which on `page` completes the listing, if it is earlier than where the
    /// pages before it had come.
    ///
    /// A second later than the page's last message: Exchange keeps fractions of a second, compares
    /// them, and leaves them out of `receivedDateTime`, so others of that second may follow.
    fn listed_down_to(&self, page: &[Message]) -> Option<UtcDateTime> {
        let arrivals: Vec<UtcDateTime> = page
            .iter()
            .map(|message| message.received_at)
            .collect::<Option<_>>()?;
        if !arrivals.is_sorted_by(|newer, older| newer >= older) {
            return None;
        }
        let reached = arrivals.last()?.checked_add(Duration::from_secs(1))?;
        self.before
            .is_none_or(|before| reached < before)
            .then_some(reached)
    }

    fn url(&self, top: usize) -> String {
        let select = message_select(self.reading.detail);
        let before = self
            .before
            .map(|before| format!("%20and%20receivedDateTime%20lt%20{before}"))
            .unwrap_or_default();
        self.client.url(&format!(
            "/mailFolders/{}/messages?$select={select}&$expand={MESSAGE_EXPAND}{}{before}{NEWEST_FIRST}&$top={top}",
            self.folder.as_str(),
            since_filter(self.floor),
        ))
    }
}

#[cfg(test)]
#[path = "fetch_window_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "fetch_window_live_tests.rs"]
mod live_tests;
