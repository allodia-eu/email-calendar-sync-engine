//! What a contact write reports: the landed write, and whether the store holds its result.

use engine_sync::{ContactReconcileReport, ContactWriteOutcome};

use crate::ApiError;

/// A landed contact write and post-write store reconciliation.
#[derive(Debug)]
pub struct ContactWrite {
    /// Durable outbox outcome.
    pub write: ContactWriteOutcome,
    /// Whether the store now contains the server-canonical card.
    pub reconciled: ContactReconciled,
}

/// A landed contact deletion and post-write tombstone reconciliation.
#[derive(Debug)]
pub struct ContactDelete {
    /// Durable outbox operation.
    pub op: engine_core::write::PendingOpId,
    /// Whether the source row and people index were reconciled.
    pub reconciled: ContactReconciled,
}

/// Post-write contact reconciliation state.
#[derive(Debug)]
pub enum ContactReconciled {
    /// Source row and people generation updated.
    Applied(ContactReconcileReport),
    /// Another pass held the contact scope through every attempt the write made (about
    /// 0.8 s), so the card could not be read again. The store still holds the pre-write card.
    ///
    /// What the engine guarantees: the debt is recorded before each attempt, and the next
    /// contact sync of this engine through the same provider
    /// ([`Engine::sync_contact_cards`](crate::Engine::sync_contact_cards),
    /// [`Engine::sync_contacts`](crate::Engine::sync_contacts), or another write's own re-read)
    /// reads it once it has released the scope. The pass holding the scope may have read before the
    /// write. What it does not: a read that then fails is dropped and left to the next sync, and a
    /// pass of another process, a restart, or a host that runs none of those passes again, leaves
    /// the store stale until it re-reads.
    Busy,
    /// The provider write landed but local reconciliation failed.
    Failed(Box<ApiError>),
}
