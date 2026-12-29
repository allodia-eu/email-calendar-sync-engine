//! Which outbox ops take a message out of a folder, read back from their payloads.

use engine_core::{
    ids::{MailboxId, ProviderKey},
    write::{PendingOpId, PendingOpKind},
};
use engine_provider::{MailEdit, MessageReport};
use engine_store::PendingOpRow;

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
