//! A folder's list drawn as conversations ([`ConversationReader`]), over the reads a list already
//! has: the walk of `membership_mailbox_date` below a place, and the seek of
//! `message_account_thread` for each conversation it meets.
//!
//! Several statements answer one read, so they run in one transaction: a sync that commits between
//! two of them would otherwise move a conversation out from under the walk.

use engine_core::ids::{AccountId, MailboxId, ProviderKey};
use engine_store::{
    ConversationChanges, ConversationPage, ConversationReader, MailListRow, MailPlace,
    MailSelector, Result,
};
use rusqlite::Connection;

use super::{list_mail, own};
use crate::convert;

/// The first `limit` conversations of `mailboxes` below `after`.
///
/// # Errors
///
/// Returns [`StoreError::Backend`](engine_store::StoreError::Backend) on a backend failure or a
/// corrupt stored row.
pub(crate) fn page(
    conn: &Connection,
    mailboxes: &[(AccountId, MailboxId)],
    after: Option<&MailPlace>,
    limit: usize,
) -> Result<ConversationPage> {
    let tx = conn.unchecked_transaction().map_err(convert::backend)?;
    ConversationReader::new(mailboxes, rows(&tx)).page(after, limit)
}

/// The conversations of `mailboxes` that `keys`, messages of `account`, are in.
///
/// # Errors
///
/// As [`page`].
pub(crate) fn of_keys(
    conn: &Connection,
    mailboxes: &[(AccountId, MailboxId)],
    account: &AccountId,
    keys: &[ProviderKey],
) -> Result<ConversationChanges> {
    let tx = conn.unchecked_transaction().map_err(convert::backend)?;
    ConversationReader::new(mailboxes, rows(&tx)).of_keys(account, keys)
}

fn rows(
    conn: &Connection,
) -> impl Fn(&[AccountId], MailSelector<'_>, usize) -> Result<Vec<MailListRow>> {
    |accounts, select, limit| match own(select) {
        Some(select) => list_mail(conn, accounts, &select, limit),
        None => Ok(Vec::new()),
    }
}
