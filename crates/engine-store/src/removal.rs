//! Which outbox ops take a message out of a folder, read back from their payloads, and which
//! folders' lists leave the message out for them.

use std::collections::BTreeMap;

use engine_core::{
    ids::{MailboxId, ProviderKey},
    write::{PendingOpId, PendingOpKind},
};
use engine_provider::{MailEdit, MessageReport};

use crate::{outbox::PendingOpRow, place::MailListRow};

/// A move, permanent delete or report that is queued, or settled and not synced yet: a write that
/// takes a message out of a folder, which the store still shows it in until a sync reads what the
/// server made of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedRemoval {
    /// The op.
    pub op: PendingOpId,
    /// The message.
    pub message: ProviderKey,
    /// The folder it leaves, where the op names one: a move out of one folder. `None` for a
    /// report, a delete ([`MailEdit::Delete`] says from where) and a move that leaves the message
    /// in its destination alone.
    pub source: Option<MailboxId>,
    /// Where it goes: `None` for a delete.
    pub destination: Option<MailboxId>,
}

impl QueuedRemoval {
    /// Whether this is a permanent delete: it names neither where from nor where to.
    pub(crate) fn is_delete(&self) -> bool {
        self.source.is_none() && self.destination.is_none()
    }
}

/// The removal `row` queues, or `None` for every other write.
///
/// A change of labels is another write, though it can take a message out of a label's mailbox: the
/// store shows that one from the moment it is queued.
#[must_use]
pub fn queued_removal(row: &PendingOpRow) -> Option<QueuedRemoval> {
    let payload = || row.payload.clone();
    let (message, source, destination) = match row.kind? {
        PendingOpKind::MailEdit => match serde_json::from_value(payload()).ok()? {
            MailEdit::MoveTo {
                target,
                destination,
                source,
            } => (target, source, Some(destination)),
            MailEdit::Delete { target } => (target, None, None),
            MailEdit::SetKeywords { .. }
            | MailEdit::SetMailboxes { .. }
            | MailEdit::SetCategories { .. } => return None,
        },
        PendingOpKind::MailReport => {
            let report: MessageReport = serde_json::from_value(payload()).ok()?;
            (report.target, None, Some(report.destination))
        }
        _ => return None,
    };
    Some(QueuedRemoval {
        op: row.id,
        message,
        source,
        destination,
    })
}

/// The queued removals of one account, by message, in the order they were queued.
#[derive(Debug)]
pub(crate) struct Removals {
    of: BTreeMap<ProviderKey, Vec<QueuedRemoval>>,
    /// The account's Trash, by its role: where a permanent delete takes a message from.
    trash: Option<MailboxId>,
}

impl Removals {
    pub(crate) fn new(queued: Vec<QueuedRemoval>, trash: Option<MailboxId>) -> Self {
        let mut of: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for removal in queued {
            of.entry(removal.message.clone()).or_default().push(removal);
        }
        Self { of, trash }
    }

    /// Whether the list of `folder` leaves `row` out. Of several removals of one message the last
    /// that takes it out of `folder`, or puts it there, stands.
    pub(crate) fn hide(&self, row: &MailListRow, folder: &MailboxId) -> bool {
        let queued = self.of.get(&row.mail.key).into_iter().flatten();
        queued.fold(false, |hidden, removal| {
            removal.destination.as_ref() != Some(folder)
                && (hidden || self.leaves(removal, row, folder))
        })
    }

    fn leaves(&self, removal: &QueuedRemoval, row: &MailListRow, folder: &MailboxId) -> bool {
        match (&removal.source, &self.trash) {
            (Some(source), _) => source == folder,
            // A message in Trash is deleted from Trash alone (`MailEdit::Delete`).
            (None, Some(trash)) if removal.is_delete() => {
                trash == folder || !row.mailboxes.contains(trash)
            }
            // A report, a move that leaves the message in its destination alone, or a delete on an
            // account without a Trash.
            (None, _) => true,
        }
    }
}

#[cfg(test)]
#[path = "removal_tests.rs"]
mod tests;
