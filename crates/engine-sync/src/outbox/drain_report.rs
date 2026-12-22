//! What a drain pass reports: one entry per op it attempted, and what became of each.

use engine_core::{
    error::FailureClass,
    ids::ProviderKey,
    write::{PendingOpId, PendingOpKind},
};

/// What one drain pass did, one entry per op it attempted.
///
/// A pass that attempted nothing is not an error: an empty outbox, ops still waiting out a
/// backoff, and a queue of kinds this pass cannot dispatch all reach it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct DrainReport {
    /// The ops this pass attempted, in the order it took them.
    pub attempted: Vec<DrainedOp>,
    /// Unsettled ops this pass left alone: not yet due, behind another op, awaiting an
    /// answer only the host has, or of a kind this pass does not dispatch. None of them was
    /// leased.
    ///
    /// An op that waits for another to succeed is not counted: the other one is, unless it was
    /// refused for good, and then nothing runs either until the host acts on it.
    pub deferred: usize,
    /// The waiting ops this pass withdrew, unmade, because of one asked for after them. An op that
    /// was to wait for one of them to succeed is withdrawn with it, and not named here.
    pub withdrawn: Vec<WithdrawnOp>,
}

impl DrainReport {
    /// How many provider calls succeeded, a delivered-but-unfiled send included: the
    /// message went out either way, which is the fact a caller acts on.
    #[must_use]
    pub fn delivered(&self) -> usize {
        self.attempted
            .iter()
            .filter(|op| {
                matches!(
                    op.outcome,
                    DrainOutcome::Succeeded | DrainOutcome::SentNotFiled { .. }
                )
            })
            .count()
    }

    /// Whether this pass changed nothing, so a caller can skip a refresh.
    #[must_use]
    pub fn is_idle(&self) -> bool {
        self.attempted.is_empty() && self.withdrawn.is_empty()
    }
}

/// A waiting op that is not made, because of one asked for after it.
///
/// Its state is `Cancelled`, with no detail. A host that lists what is to be sent takes it off the
/// list. There is nothing to ask the user, unless the later change is refused: a message or a label
/// is then left as the server has it, with neither change made, and only for a folder is the older
/// one still made. The cases:
///
/// - The move of a message, or a report of it, that waits when the message is moved or reported
///   again. Not one that moves it out of another mailbox than the later move does, or into the
///   mailbox the later one moves it out of: both are made. A report that gives way to a move is
///   never sent, so the provider is not told the verdict.
/// - The deletion of a message that is moved, reported or given a label mailbox since.
/// - The change of a label's name, or of its colour, when the same is changed again; either when
///   the label is deleted; and the deletion of a label renamed or recoloured since.
/// - The removal of a folder that is renamed or moved since, or put in Trash instead.
/// - The rename or move of a folder that is renamed, moved or removed again: only once the later
///   change was made, with what the older one asked for besides
///   ([`edit_mailbox`](crate::edit_mailbox)).
///
/// A driver that makes a change at once ([`edit_mail`](crate::edit_mail) and the others) withdraws
/// the waiting ones the same way, and a send or a draft save the waiting saves of the draft; the
/// answer to the change asked for says nothing of them.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct WithdrawnOp {
    /// The op that is not made.
    pub id: PendingOpId,
    /// Which write it was.
    pub kind: PendingOpKind,
    /// The op asked for after it that it gave way to.
    pub by: PendingOpId,
}

/// One op a drain pass attempted, and what became of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrainedOp {
    /// The durable op.
    pub id: PendingOpId,
    /// Which write it was.
    pub kind: PendingOpKind,
    /// What the provider call did.
    pub outcome: DrainOutcome,
    /// The key the provider resolved the write to, when it succeeded and there is one.
    ///
    /// **This is the only place a caller learns what a queued write became.** An op that
    /// parked while offline succeeds with nobody watching, and the account then holds an
    /// object the caller has never seen a key for. A draft is what makes it matter: the
    /// next save has to name the copy it supersedes, or it stores a second one beside it,
    /// and on three of the four adapters the key is not the one that went in
    /// (`providers.md`).
    pub provider_key: Option<ProviderKey>,
}

/// The outcome of one drained op.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DrainOutcome {
    /// The provider call succeeded and the op settled.
    Succeeded,
    /// A submission was **delivered** and the sender's copy was not filed.
    ///
    /// Its own variant because the two facts have to travel together: folding it into
    /// [`Succeeded`](DrainOutcome::Succeeded) loses the copy in silence, and folding it
    /// into a failure invites re-sending mail the recipients already have. The op is
    /// settled either way — the mail has gone.
    SentNotFiled {
        /// Why filing failed: a class and protocol detail, never draft content.
        detail: String,
    },
    /// The call failed retryably, so the op is queued again for a later pass.
    Parked {
        /// How it failed.
        class: FailureClass,
        /// How many attempts it has now had.
        attempts: u32,
    },
    /// The call failed in a way no retry fixes, or the op ran out of attempts. It will
    /// not be attempted again.
    Failed {
        /// How it failed.
        class: FailureClass,
    },
    /// The server may have made the write, and no answer says so. It is **never** repeated: a
    /// send would go out twice, and a change could undo what another client did since.
    ///
    /// A send and a draft save stay in the outbox, held with the user's words, until the host says
    /// what became of them (`Store::confirm_pending_op`) or gives a draft save up. Any other change
    /// has left the outbox, and the next sync shows what the server holds;
    /// [`DrainedOp::kind`] tells which it was.
    AwaitingConfirmation {
        /// The provider's description of the ambiguity.
        detail: String,
    },
    /// The stored payload could not be read as the request its kind names, so the op
    /// never reached the provider and is settled.
    ///
    /// Distinct from [`Failed`](DrainOutcome::Failed), which is the provider refusing:
    /// nothing was asked of it. A payload written by a build this one cannot read reaches
    /// here, and no number of retries changes that, so the op settles rather than
    /// blocking the pass behind it for ever.
    Undecodable {
        /// What could not be decoded.
        detail: String,
    },
}
