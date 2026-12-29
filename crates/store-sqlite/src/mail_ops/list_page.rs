//! A folder's list as a host draws it ([`MailListReader`]), over the reads a list already has: the
//! walk of `membership_mailbox_date` below a place, the seek of `message_account_thread` for each
//! conversation it meets, and the queue.
//!
//! Several statements answer one read, so they run in one transaction: a sync that commits between
//! two of them would otherwise move a conversation out from under the walk, or drop a removal from
//! the queue whose message the walk still finds.

use engine_core::{
    ids::{AccountId, MailboxId},
    sync::ObjectKind,
    time::UtcDateTime,
};
use engine_store::{
    MailListGrouping, MailListReader, MailListRow, MailListSource, MailSelector, PendingOpRow,
    Result,
};
use rusqlite::{Connection, Transaction};
use serde_json::Value;

use super::{list_mail, own};
use crate::{convert, outbox_ops, scope_ops};

/// What `answer` reads of the list `mailboxes` make, from one state of the store.
///
/// # Errors
///
/// Returns [`StoreError::Backend`](engine_store::StoreError::Backend) on a backend failure or a
/// corrupt stored row.
pub(crate) fn read<R>(
    conn: &Connection,
    now: UtcDateTime,
    mailboxes: &[(AccountId, MailboxId)],
    grouping: MailListGrouping,
    answer: impl FnOnce(&MailListReader<'_, Source<'_>>) -> Result<R>,
) -> Result<R> {
    let tx = conn.unchecked_transaction().map_err(convert::backend)?;
    answer(&MailListReader::new(
        Source { tx, now },
        mailboxes,
        grouping,
    )?)
}

/// The reads of one transaction.
pub(crate) struct Source<'a> {
    tx: Transaction<'a>,
    now: UtcDateTime,
}

impl MailListSource for Source<'_> {
    fn list_mail(
        &self,
        accounts: &[AccountId],
        select: MailSelector<'_>,
        limit: usize,
    ) -> Result<Vec<MailListRow>> {
        match own(select) {
            Some(select) => list_mail(&self.tx, accounts, &select, limit),
            None => Ok(Vec::new()),
        }
    }

    fn list_mail_edits(&self, account: &AccountId) -> Result<Vec<PendingOpRow>> {
        outbox_ops::list_mail_edits(&self.tx, account, self.now)
    }

    fn mailboxes(&self, account: &AccountId) -> Result<Vec<Value>> {
        let mut found = Vec::new();
        for scope in scope_ops::account_scopes(&self.tx, account)? {
            if scope.object_kind() == Some(ObjectKind::Mailbox) {
                let stored = scope_ops::scope_objects(&self.tx, &convert::scope_key(&scope))?;
                found.extend(stored.into_iter().map(|(_, payload)| payload));
            }
        }
        Ok(found)
    }
}
