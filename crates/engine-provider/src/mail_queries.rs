//! A mailbox's list, answered by the server a page at a time, for a host that keeps no copy of the
//! mail.

use async_trait::async_trait;
use engine_core::{
    ids::{MailboxId, ProviderKey, ThreadId},
    mail::{MailboxRole, Message},
};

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

/// Where in a list a page starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListFrom {
    /// The zero-based position. A row that comes or goes above it shifts what is there.
    Position(u32),
    /// The row that follows this one, wherever the row now is: the last row of the page before.
    After(ProviderKey),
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
    /// The row this page was to follow ([`ListFrom::After`]) is no longer in the list, so the page
    /// is the list's first one: a host replaces the rows it holds.
    pub from_top: bool,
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

/// Lists answered by the server.
#[async_trait]
pub trait MailQueries: Send + Sync {
    /// Up to `limit` rows of `list` starting at `from`; fewer where the server answers fewer at
    /// once, and none past its end. A mailbox the account does not have is not an error: it is
    /// absent from [`ListPage::folders`].
    ///
    /// # Errors
    ///
    /// Returns a classified [`ProviderError`](crate::ProviderError) when the server cannot be
    /// asked or refuses.
    async fn page(&self, list: &MailList, from: &ListFrom, limit: u32) -> ProviderResult<ListPage>;
}
