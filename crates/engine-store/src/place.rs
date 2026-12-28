//! A row of a mail list, and its place in a folder's list, which the next page starts after.

use engine_core::{
    ids::{AccountId, MailboxId, ProviderKey},
    mail::{Category, Keyword, LabelId, LabelMailboxes},
    search_index::MailRow,
    time::UtcDateTime,
};

/// One row of a mail list read: the stored [`MailRow`], the account it belongs to, and the
/// collections it is filed in.
///
/// The account is carried per row because one read spans several of them — an "all inboxes" view
/// is one query, not a loop with a merge in the caller. The mailboxes are carried because a host
/// decides what is in the *viewed* folder, and a message's placement is a separate axis from its
/// identity (JMAP objects hold several memberships; two IMAP copies are distinct objects with one
/// each).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailListRow {
    /// The account the message belongs to.
    pub account: AccountId,
    /// The mailboxes/labels the message is filed in.
    pub mailboxes: Vec<MailboxId>,
    /// Every keyword on the message — the system ones the row's `flags` also carries as a
    /// bitfield, plus any user keyword or provider label.
    ///
    /// Carried because this read is the message's **whole mutable state**, not only the part a
    /// list paints: the stored payload deliberately holds none of it, so anything rebuilding a
    /// `Message` from storage gets the complete set here rather than from a second read that
    /// could be forgotten.
    pub keywords: Vec<Keyword>,
    /// Every category on the message; empty where the provider keeps none.
    pub categories: Vec<Category>,
    /// The stored row.
    pub mail: MailRow,
}

impl MailListRow {
    /// Projects a normalized message into the list row the store would have written for it.
    ///
    /// A host that watches a sync stream sees whole [`Message`](engine_core::mail::Message)s go by
    /// and has to place them in a list it is already holding. Doing that means projecting them the
    /// way the store does — so it happens here, through the same
    /// [`project_message`](engine_core::search_index::project_message), rather than a second time
    /// in each host with its own idea of what a row's sender or preview is.
    ///
    /// The columns only a store knows are left empty: a derived thread, a computed preview, and
    /// the date of a message that has no `received_at`. A message a sync has committed carries
    /// the last one.
    #[must_use]
    pub fn project(account: &AccountId, message: &engine_core::mail::Message) -> Self {
        Self {
            account: account.clone(),
            mailboxes: message.mailboxes.iter().cloned().collect(),
            keywords: message.keywords.iter().cloned().collect(),
            categories: message.categories.iter().cloned().collect(),
            mail: engine_core::search_index::project_message(message).row,
        }
    }

    /// The message's labels, on whichever axis its provider keeps them ([`LabelId`]).
    /// `label_mailboxes` is its account's, from the account's mailbox list.
    #[must_use]
    pub fn labels(&self, label_mailboxes: &LabelMailboxes) -> Vec<LabelId> {
        label_mailboxes.labels_of(&self.keywords, &self.mailboxes, &self.categories)
    }

    /// Where this row stands in a folder's list.
    #[must_use]
    pub fn place(&self) -> MailPlace {
        MailPlace {
            date: self.mail.date_utc,
            account: self.account.clone(),
            key: self.mail.key.clone(),
        }
    }
}

/// Where a row stands in a folder's list, or a unified inbox's
/// ([`MailSelector::FiledIn`](crate::MailSelector::FiledIn)).
///
/// The list runs from the greatest place to the least: newest first, undated last, ties broken on
/// account, then key. A place holds whether or not its message is still stored. Two copies of one
/// message in two scopes of an account (a move that only one folder's sync has seen) share a place
/// and are listed once; the copy kept may name the old folder until the next sync.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct MailPlace {
    /// The row's date, `None` when the message has none.
    pub date: Option<UtcDateTime>,
    /// The account it belongs to.
    pub account: AccountId,
    /// The message.
    pub key: ProviderKey,
}
