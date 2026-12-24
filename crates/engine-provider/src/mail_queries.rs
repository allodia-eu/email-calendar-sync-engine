//! A mailbox's list, answered by the server a page at a time, for a host that keeps no copy of the
//! mail.
//!
//! Two forms. [`MailQueries::page`] reads by position, which lets a reader jump, and moves when
//! mail arrives or goes. [`MailQueries::page_after`] reads from a place in the list's own order,
//! which does not: it is what [`query_page`](crate::query_page) pages one or more mailboxes with.

use core::num::NonZeroU32;

use async_trait::async_trait;
use engine_core::{
    ids::{MailboxId, ProviderKey, ThreadId},
    mail::{MailPosition, MailboxRole, Message},
    time::UtcDateTime,
};
use engine_search::SourceAnswer;

use crate::ProviderResult;

/// The list of one mailbox, newest arrival first.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct MailList {
    /// The mailbox.
    pub mailbox: MailboxId,
    /// One row per conversation, for its newest message in the mailbox, rather than one per
    /// message.
    pub collapse_threads: bool,
}

impl MailList {
    /// One row per message of `mailbox`.
    #[must_use]
    pub fn messages(mailbox: MailboxId) -> Self {
        Self {
            mailbox,
            collapse_threads: false,
        }
    }

    /// One row per conversation with a message in `mailbox`.
    #[must_use]
    pub fn conversations(mailbox: MailboxId) -> Self {
        Self {
            mailbox,
            collapse_threads: true,
        }
    }
}

/// The server's name for what a list held. Two pages with the same one are slices of the same
/// list. It is not a feed's [`Checkpoint`](crate::Checkpoint): no pass starts from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListState(String);

impl ListState {
    /// The state as the server named it.
    #[must_use]
    pub fn new(state: impl Into<String>) -> Self {
        Self(state.into())
    }

    /// The server's string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// One page of a list.
#[derive(Debug, Clone, PartialEq)]
pub struct ListPage {
    /// The rows, in the list's order: what a list draws (conversation, mailboxes, keywords,
    /// sender, subject, preview, arrival, attachments), not the whole message.
    pub messages: Vec<Message>,
    /// The position of the first row, as the server applied it.
    pub position: u32,
    /// The list's length, when the server counted it.
    pub total: Option<u32>,
    /// The list's state, where the server has one.
    pub state: Option<ListState>,
    /// For a list of conversations, the one behind each row, in the rows' order. One the server
    /// no longer finds is absent.
    pub threads: Vec<ListThread>,
    /// The account's mailboxes as this read saw them: what a row's mailboxes are read against.
    /// Read with every page, which costs an account with more mailboxes than one request lists
    /// some further requests each time.
    pub folders: Vec<ListFolder>,
    /// Messages the server named for this page, as a row or in a conversation, whose answer could
    /// not be read (one filed in no mailbox, for example). They are in neither
    /// [`messages`](Self::messages) nor any [`members`](ListThread::members), and still counted in
    /// [`total`](Self::total) and [`size`](ListThread::size).
    pub unreadable: Vec<ProviderKey>,
}

/// A conversation behind one row.
#[derive(Debug, Clone, PartialEq)]
pub struct ListThread {
    /// Its id.
    pub id: ThreadId,
    /// How many messages it holds, in every mailbox.
    pub size: usize,
    /// Its messages, oldest first, the listed one included. A very long conversation has only its
    /// newest beside the listed one, and one that cannot be read is absent
    /// ([`ListPage::unreadable`]), so there may be fewer than `size`. Each carries its
    /// mailboxes, keywords, sender, preview, arrival and attachment flag.
    pub members: Vec<Message>,
}

/// A mailbox as a list needs it: which it is, and what it is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListFolder {
    /// The mailbox.
    pub id: MailboxId,
    /// Its role, if it has one.
    pub role: Option<MailboxRole>,
}

/// Where in the list of a mailbox to read on from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListPlace {
    /// The mailbox.
    pub mailbox: MailboxId,
    /// Where its rows start.
    pub start: ListStart,
}

/// Where the rows of a list start. No message has to be there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListStart {
    /// At the newest.
    Top,
    /// After this position: where a page left off.
    After(MailPosition),
    /// With the newest that arrived before this instant: below a copy that holds everything from
    /// it on.
    Before(UtcDateTime),
}

impl From<Option<&MailPosition>> for ListStart {
    fn from(place: Option<&MailPosition>) -> Self {
        place.cloned().map_or(Self::Top, Self::After)
    }
}

/// How many messages that arrived in one second a server is asked for at most, to put them in
/// order.
///
/// No server says how it orders equal dates, so an adapter reads the whole second and orders it
/// itself. A mailbox filled by a careless import can have thousands in one, and reading those for
/// a page of fifty is not reasonable: past the bound the list stops above them and says so
/// ([`SourceCoverage::StopsAt`](engine_search::SourceCoverage::StopsAt)).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TieBound(pub NonZeroU32);

impl Default for TieBound {
    /// 256.
    fn default() -> Self {
        Self(NonZeroU32::new(256).expect("not zero"))
    }
}

/// Lists answered by the server.
#[async_trait]
pub trait MailQueries: Send + Sync {
    /// Up to `limit` rows of `list` from the zero-based `position`; fewer where the server
    /// answers fewer at once. A mailbox the account does not have is not an error: it is absent
    /// from [`ListPage::folders`].
    ///
    /// # Errors
    ///
    /// Returns a classified [`ProviderError`](crate::ProviderError) when the server cannot be
    /// asked or refuses.
    async fn page(&self, list: &MailList, position: u32, limit: u32) -> ProviderResult<ListPage>;

    /// The messages of each of `places` from there on, in the places' order: as many of each as
    /// fill a page of `limit` rows, in the order of [`MailPosition`] reversed, none left out down
    /// to the last one given.
    ///
    /// All of an account's mailboxes a page needs are asked for together, so that they cost one
    /// request where the protocol takes several questions in one.
    ///
    /// Fewer rows where the server gives fewer at once
    /// ([`SourceRows::more`](engine_search::SourceRows::more) says there are others). A mailbox the
    /// account does not have is an answer:
    /// [`Unavailable::NoSuchMailbox`](engine_search::Unavailable::NoSuchMailbox).
    ///
    /// # Errors
    ///
    /// Each place has a result of its own: a classified
    /// [`ProviderError`](crate::ProviderError) when the server cannot be asked for it or refuses.
    async fn page_after(
        &self,
        places: &[ListPlace],
        limit: NonZeroU32,
        ties: TieBound,
    ) -> Vec<ProviderResult<SourceAnswer>>;
}
