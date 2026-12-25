//! A row's place in a folder's list, which the next page of the list starts after.

use engine_core::{
    ids::{AccountId, ProviderKey},
    time::UtcDateTime,
};

use crate::read::MailListRow;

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

impl MailListRow {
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
