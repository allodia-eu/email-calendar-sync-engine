//! Whether a filtered delta listed its whole window, and what it left out.
//!
//! Microsoft documents that a message delta under a `$filter` "returns only up to 5,000 messages"
//! (<https://learn.microsoft.com/en-us/graph/delta-query-messages>), and nothing in the answer
//! would say that it was cut. The plain `/messages` collection has no documented limit, so
//! [`WindowCheck`] asks it how many messages the window holds and, where that is not what the
//! delta listed, reads the window from it ([`WindowListing`]).
//!
//! The listing asks for each page by date and does not follow `@odata.nextLink`. That link counts
//! messages (`$skip`), so one deleted while the window is read would move another past the reader,
//! and the store would remove it as absent.

use core::time::Duration;
use std::collections::HashSet;

use engine_core::{
    error::FailureClass,
    ids::{MailboxId, ProviderKey},
    mail::Message,
    time::{CalendarDate, UtcDateTime},
};
use engine_provider::SyncPage;
use serde_json::Value;

use super::{NEWEST_FIRST, odata_link, since_filter, value_array};
use crate::{
    error::GraphError,
    json::instant,
    normalize::{MESSAGE_EXPAND, message_select},
    readable::Reading,
    transport::GraphClient,
};

/// The most messages a page of `/messages` holds
/// (<https://learn.microsoft.com/en-us/graph/api/user-list-messages>).
const MAX_LIST_PAGE: usize = 1_000;

/// What a filtered delta has listed of its window.
#[derive(Debug, Default)]
pub(crate) struct Listed {
    keys: HashSet<ProviderKey>,
    /// Those that came without an `internetMessageId`. A delta names the calendar items and
    /// contacts of a mail folder too, which `/messages` neither lists nor counts, and they have
    /// none (`graph.md`).
    without_id: HashSet<ProviderKey>,
}

impl Listed {
    /// Adds a page of the delta, and the keys on it that came without an `internetMessageId`. What
    /// the page takes back is no longer listed, whatever page had named it.
    pub(crate) fn add(&mut self, page: &SyncPage<Message>, without_id: Vec<ProviderKey>) {
        self.keys.extend(page.present.iter().cloned());
        self.without_id.extend(without_id);
        for key in &page.removed {
            self.keys.remove(key);
            self.without_id.remove(key);
        }
    }

    /// How many of them `/messages` is sure to count: at most as many as it does count.
    fn counted(&self) -> usize {
        self.keys.len() - self.without_id.len()
    }
}

/// A page of what the delta left out.
#[derive(Debug)]
pub(crate) struct LeftOut {
    /// The messages the delta had not listed.
    pub(crate) messages: Vec<Message>,
    /// Those of them that could not be read
    /// ([`Unreadable::Named`](crate::readable::Unreadable::Named)).
    pub(crate) unreadable: Vec<ProviderKey>,
    /// Every key the page named.
    pub(crate) present: Vec<ProviderKey>,
}

/// Compares what a delta [`Listed`] with the window, and reads what it left out.
#[derive(Debug)]
pub(crate) struct WindowCheck<'a> {
    listing: WindowListing<'a>,
    listed: Listed,
    found_more: bool,
    state: State,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Counting,
    Reading,
    Ended { whole: bool },
}

impl<'a> WindowCheck<'a> {
    pub(crate) fn new(listing: WindowListing<'a>, listed: Listed) -> Self {
        Self {
            listing,
            listed,
            found_more: false,
            state: State::Counting,
        }
    }

    /// Whether every message in the window has been listed, by the delta or since.
    pub(crate) fn is_whole(&self) -> bool {
        self.state == State::Ended { whole: true }
    }

    /// The next page of what the delta left out, or `None` at the end.
    ///
    /// # Errors
    ///
    /// A failure that may pass. One that would meet every later pass too ends the check instead,
    /// [not whole](Self::is_whole), so that the folder's sync goes on.
    pub(crate) async fn next(&mut self) -> Result<Option<LeftOut>, GraphError> {
        if self.state == State::Counting {
            let count = lasting(self.listing.count().await)?.flatten();
            // A smaller count proves no more than a larger one: messages deleted since the delta
            // may be more than it left out.
            self.state = if count == Some(self.listed.counted()) {
                State::Ended { whole: true }
            } else {
                State::Reading
            };
        }
        if self.state != State::Reading {
            return Ok(None);
        }
        let Some(page) = lasting(self.listing.next().await)? else {
            self.state = State::Ended { whole: false };
            return Ok(None);
        };
        let present: Vec<_> = (page.messages.iter())
            .map(|message| message.id.key().clone())
            .chain(page.unreadable.iter().cloned())
            .collect();
        for key in &present {
            self.listed.without_id.remove(key);
        }
        let messages: Vec<_> = (page.messages.into_iter())
            .filter(|message| self.listed.keys.insert(message.id.key().clone()))
            .collect();
        let unreadable: Vec<_> = (page.unreadable.into_iter())
            .filter(|key| self.listed.keys.insert(key.clone()))
            .collect();
        self.found_more |= !(messages.is_empty() && unreadable.is_empty());
        self.state = match page.rest {
            Rest::More => State::Reading,
            Rest::Unproven => State::Ended { whole: false },
            // A delta that was cut and named items `/messages` does not may have left out more of
            // those, which nothing here can list.
            Rest::Nothing => State::Ended {
                whole: !self.found_more || self.listed.without_id.is_empty(),
            },
        };
        Ok(Some(LeftOut {
            messages,
            unreadable,
            present,
        }))
    }
}

/// `None` for a failure that a later pass would meet again, and the failure for any other.
fn lasting<T>(answer: Result<T, GraphError>) -> Result<Option<T>, GraphError> {
    match answer {
        Ok(answer) => Ok(Some(answer)),
        Err(error) if may_pass(&error) => Err(error),
        Err(_) => Ok(None),
    }
}

/// Whether the same request may succeed in a later pass. A `408` may, although its class is
/// permanent.
fn may_pass(error: &GraphError) -> bool {
    matches!(
        error.failure_class(),
        FailureClass::Retryable | FailureClass::RateLimited | FailureClass::Authentication
    ) || matches!(error, GraphError::Status { status: 408, .. })
}

/// Whether the server answered that it failed.
fn is_server_fault<T>(answer: &Result<T, GraphError>) -> bool {
    matches!(
        answer,
        Err(GraphError::Status {
            status: 500..=599,
            ..
        })
    )
}

/// One page of a [`WindowListing`]: its messages, and what is known of the rest.
#[derive(Debug)]
pub(crate) struct WindowPage {
    pub(crate) messages: Vec<Message>,
    /// The messages that could not be read
    /// ([`Unreadable::Named`](crate::readable::Unreadable::Named)).
    pub(crate) unreadable: Vec<ProviderKey>,
    pub(crate) rest: Rest,
}

/// What follows a [`WindowPage`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rest {
    /// More pages.
    More,
    /// Nothing: the pages have named every message `/messages` holds in the window.
    Nothing,
    /// Nothing that can be read, and the pages may have missed messages.
    Unproven,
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
    /// The server's own link to the next page, once the dates lead no further.
    link: Option<String>,
    /// The links followed so far.
    followed: HashSet<String>,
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
            link: None,
            followed: HashSet::new(),
        }
    }

    /// How many messages `/messages` holds in the window, if the answer says.
    pub(crate) async fn count(&self) -> Result<Option<usize>, GraphError> {
        let url = self.client.url(&format!(
            "/mailFolders/{}/messages?$count=true&$top=1&$select=id{}",
            self.folder.as_str(),
            since_filter(self.floor),
        ));
        let count = self.client.get(&url).await?;
        let count = count.get("@odata.count").and_then(Value::as_u64);
        Ok(count.and_then(|count| usize::try_from(count).ok()))
    }

    /// The next page. Messages of the second the last page ended in are listed again.
    ///
    /// Where a page of the largest size gets no further by date, because one second fills it or it
    /// is out of order, the rest is read by the server's links and stays [`Rest::Unproven`]. A
    /// server that fails twice on such a link ends the listing: no later pass could prove more.
    pub(crate) async fn next(&mut self) -> Result<WindowPage, GraphError> {
        let mut top = self.page_size;
        loop {
            let url = self.link.take().unwrap_or_else(|| self.url(top));
            let by_date = self.followed.is_empty();
            let mut answer = self.client.get(&url).await;
            if !by_date && is_server_fault(&answer) {
                answer = self.client.get(&url).await;
                if is_server_fault(&answer) {
                    return Ok(WindowPage {
                        messages: Vec::new(),
                        unreadable: Vec::new(),
                        rest: Rest::Unproven,
                    });
                }
            }
            let doc = answer?;
            let (mut messages, mut unreadable) = (Vec::new(), Vec::new());
            // Read from the entries: one that is no readable message still has its place in the
            // order.
            let mut arrivals = Vec::new();
            for entry in value_array(&doc, "messages")? {
                match self.reading.message(entry, entry)? {
                    Ok(message) => messages.push(message),
                    Err(key) => unreadable.push(key),
                }
                arrivals.push(instant(entry, "receivedDateTime"));
            }
            let rest = match odata_link(&doc, "@odata.nextLink") {
                None if by_date => Rest::Nothing,
                None => Rest::Unproven,
                Some(link) => match self.listed_down_to(&arrivals).filter(|_| by_date) {
                    Some(before) => {
                        self.before = Some(before);
                        Rest::More
                    }
                    None if by_date && top < MAX_LIST_PAGE => {
                        top = MAX_LIST_PAGE;
                        continue;
                    }
                    // A link seen before would be followed for ever.
                    None if self.followed.insert(link.clone()) => {
                        self.link = Some(link);
                        Rest::More
                    }
                    None => Rest::Unproven,
                },
            };
            return Ok(WindowPage {
                messages,
                unreadable,
                rest,
            });
        }
    }

    /// The instant from which on a page of these `arrivals` completes the listing, if it is earlier
    /// than where the pages before it had come.
    ///
    /// A second later than the page's last message: `receivedDateTime` leaves out the fraction the
    /// server compares, so others of that second may follow (`graph.md`).
    fn listed_down_to(&self, arrivals: &[Option<UtcDateTime>]) -> Option<UtcDateTime> {
        let arrivals: Vec<UtcDateTime> = arrivals.iter().copied().collect::<Option<_>>()?;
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
