//! Which outbox ops take a message out of a folder, read back from their payloads, and which
//! folders' lists leave the message out for them.

use std::collections::BTreeMap;

use engine_core::{
    ids::{MailboxId, ProviderKey},
    write::{PendingOpId, PendingOpKind},
};
use engine_provider::{FilingRules, MailEdit, MailRemoval, MessageReport};

use crate::{error::Result, outbox::PendingOpRow, place::MailListRow};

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
    /// report, a delete ([`MailRemoval::takes_out_of`] says from where) and a move that leaves the
    /// message in its destination alone.
    pub source: Option<MailboxId>,
    /// Where it goes: `None` for a delete.
    pub destination: Option<MailboxId>,
}

/// The removal `row` queues, or `None` for every other write.
///
/// A change of labels is another write, though it can take a message out of a label's mailbox: the
/// store shows that one from the moment it is queued.
#[must_use]
pub fn queued_removal(row: &PendingOpRow) -> Option<QueuedRemoval> {
    let (message, removal) = removal_of(row)?;
    Some(QueuedRemoval {
        op: row.id,
        message,
        destination: removal.destination().cloned(),
        source: match removal {
            MailRemoval::Move { source, .. } => source,
            MailRemoval::Report { .. } | MailRemoval::Delete => None,
        },
    })
}

fn removal_of(row: &PendingOpRow) -> Option<(ProviderKey, MailRemoval)> {
    let payload = || row.payload.clone();
    match row.kind? {
        PendingOpKind::MailEdit => {
            let edit: MailEdit = serde_json::from_value(payload()).ok()?;
            Some((edit.target().clone(), MailRemoval::of_edit(&edit)?))
        }
        PendingOpKind::MailReport => {
            let report: MessageReport = serde_json::from_value(payload()).ok()?;
            let removal = MailRemoval::of_report(&report);
            Some((report.target, removal))
        }
        _ => None,
    }
}

/// The queued removals of one account, by message, in the order they were queued.
#[derive(Debug, Default)]
pub(crate) struct Removals {
    of: BTreeMap<ProviderKey, Vec<MailRemoval>>,
    rules: FilingRules,
}

impl Removals {
    /// The removals among `queued`, with the account's `rules`, asked for only where there are any.
    pub(crate) fn read(
        queued: &[PendingOpRow],
        rules: impl FnOnce() -> Result<FilingRules>,
    ) -> Result<Self> {
        let mut of: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for (message, removal) in queued.iter().filter_map(removal_of) {
            of.entry(message).or_default().push(removal);
        }
        if of.is_empty() {
            return Ok(Self::default());
        }
        Ok(Self {
            of,
            rules: rules()?,
        })
    }

    /// Whether the list of `folder` leaves `row` out. Of several removals of one message the last
    /// that takes it out of `folder`, or puts it there, stands.
    pub(crate) fn hide(&self, row: &MailListRow, folder: &MailboxId) -> bool {
        let queued = self.of.get(&row.mail.key).into_iter().flatten();
        queued.fold(false, |hidden, removal| {
            removal.destination() != Some(folder)
                && (hidden || removal.takes_out_of(folder, &row.mailboxes, &self.rules))
        })
    }
}

#[cfg(test)]
#[path = "removal_tests.rs"]
mod tests;
