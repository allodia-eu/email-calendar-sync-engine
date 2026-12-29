//! What recording an outcome does to an op, decided once for every backend.
//!
//! A store records an outcome from three places: a worker reporting its own attempt
//! (`mark_pending_op`), the recovery of an attempt whose worker is gone, and the queue read,
//! which shows a dead attempt as its recovery will leave it. All three go through
//! [`record_outcome`], so the in-memory store, SQLite and a read of either cannot disagree about
//! where an op lands.

use engine_core::{
    error::FailureClass,
    time::UtcDateTime,
    write::{PendingOpKind, PendingOutcome},
};

use crate::{
    error::{Result, StoreError},
    outbox::{MAX_ATTEMPTS, PendingOpState, retry_delay},
};

/// Where an op stands once an outcome is recorded on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recorded {
    /// The lifecycle state it moves to.
    pub state: PendingOpState,
    /// The attempt count, this attempt included.
    pub attempts: u32,
    /// When a parked retry becomes due, if it parked.
    pub next_attempt_at: Option<UtcDateTime>,
    /// How the attempt failed, if it did.
    pub failure_class: Option<FailureClass>,
    /// The detail an ambiguous outcome carries, or what a parked send is marked with
    /// ([`is_unproven_send`]).
    pub detail: Option<String>,
    /// Whether the attempt's hand-over record stays on the op.
    ///
    /// Only an ambiguous outcome keeps it: the record is what lets the attempt that handed the
    /// message over still report what became of it. A definitive answer, refusal or
    /// acceptance, ends the question, and the next attempt starts with none.
    pub keeps_hand_over: bool,
}

/// Whether a retryable failure of `kind` settles once [`MAX_ATTEMPTS`] are spent.
///
/// A send does not. It is the user's own work, and the outbox is the only copy the engine
/// keeps: settling it on a count turns a server that was down for an afternoon into a message
/// that is quietly not going to be sent. Waiting costs nothing, because an attempt happens
/// only when the host drains the outbox, and the row stays listed with its attempts and its
/// last failure, so a host can say why it has not gone and the user can withdraw it.
#[must_use]
pub fn settles_on_attempts(kind: Option<PendingOpKind>) -> bool {
    kind != Some(PendingOpKind::MailSubmit)
}

/// Whether an op of `kind` whose outcome is unknown is held until someone says what became of it.
///
/// A send and a draft save are: each is words the user wrote, and the op may be the only copy of
/// them. No claim takes a held op, so nothing repeats it on its own. Every other write is let go
/// ([`PendingOpState::Cancelled`], with the detail kept): the next sync shows what the server
/// holds, and the user can make the change again.
#[must_use]
pub fn is_held_when_unknown(kind: Option<PendingOpKind>) -> bool {
    match kind {
        None | Some(PendingOpKind::MailSubmit | PendingOpKind::MailDraftPut) => true,
        Some(_) => false,
    }
}

/// Whether an op that reads `state` and `detail` was let go because nobody knows whether the
/// server made its change, rather than withdrawn by the host, which leaves no detail.
#[must_use]
pub fn was_let_go(state: PendingOpState, detail: Option<&str>) -> bool {
    state == PendingOpState::Cancelled && detail.is_some()
}

/// Whether the host may withdraw an op of `kind` in `state`: one still queued, a send that settled
/// `Failed`, or a draft save held because its outcome is unknown, which a later save of the draft
/// or its removal makes pointless. A send held for that reason may be in front of its recipients,
/// so only an answer resolves it.
#[must_use]
pub fn is_withdrawable(kind: Option<PendingOpKind>, state: PendingOpState) -> bool {
    match state {
        PendingOpState::Pending => true,
        PendingOpState::Failed => stays_listed(kind, state),
        PendingOpState::NeedsConfirmation => kind == Some(PendingOpKind::MailDraftPut),
        PendingOpState::InFlight | PendingOpState::Succeeded | PendingOpState::Cancelled => false,
    }
}

/// What a send parked by a failure is marked with: the attempt certainly delivered nothing.
const NOTHING_WAS_SENT: &str = "the server did not take the message";

/// Whether an attempted send that has not settled lacks the word that its last failure delivered
/// nothing, so that it must be held rather than sent.
///
/// [`record_outcome`] marks every send it parks. A build that parked a send without the mark did so
/// after a server error too, which can follow a delivery, and its row does not say which failure it
/// was. A send queued again by the host's own decision keeps no retryable class, and one never
/// attempted has no attempt behind it: neither is held.
///
/// Nor is a send whose **one** attempt was throttled: that build used the class only where the
/// server had refused the request, or the sign-in before it. After two attempts it says nothing of
/// the first.
#[must_use]
pub fn is_unproven_send(
    kind: Option<PendingOpKind>,
    attempts: u32,
    failure_class: Option<FailureClass>,
    detail: Option<&str>,
) -> bool {
    kind == Some(PendingOpKind::MailSubmit)
        && attempts > 0
        && !(attempts == 1 && failure_class == Some(FailureClass::RateLimited))
        && failure_class.is_some_and(FailureClass::is_retryable)
        && detail.is_none()
}

/// Where an op for which [`is_unproven_send`] holds stands, after the `attempts` it has made.
#[must_use]
pub fn unproven_send(attempts: u32) -> Recorded {
    Recorded {
        state: PendingOpState::NeedsConfirmation,
        attempts,
        next_attempt_at: None,
        failure_class: None,
        detail: Some(
            "an earlier attempt failed without a record of whether the message had been sent"
                .to_owned(),
        ),
        keeps_hand_over: false,
    }
}

/// Records `outcome` on an op of `kind` that had made `attempts_before` attempts, at `now`.
///
/// A retryable failure parks the op in `Pending` with a backoff from [`retry_delay`]; every
/// other failure, and a retryable one that has spent its attempts where
/// [`settles_on_attempts`] says it can, settles it as `Failed`. An unknown outcome is never
/// repeated: it holds the op or lets it go ([`is_held_when_unknown`]).
///
/// # Errors
///
/// [`StoreError::Backend`] if the retry instant overflows.
pub fn record_outcome(
    kind: Option<PendingOpKind>,
    attempts_before: u32,
    outcome: &PendingOutcome,
    now: UtcDateTime,
) -> Result<Recorded> {
    let attempts = attempts_before.saturating_add(1);
    let recorded = match outcome {
        PendingOutcome::Succeeded { .. } => Recorded {
            state: PendingOpState::Succeeded,
            attempts,
            next_attempt_at: None,
            failure_class: None,
            detail: None,
            keeps_hand_over: false,
        },
        PendingOutcome::Failed { class, retry_after } => {
            let parks =
                class.is_retryable() && (!settles_on_attempts(kind) || attempts < MAX_ATTEMPTS);
            let next_attempt_at = if parks {
                let due = now
                    .checked_add(retry_delay(attempts, *retry_after))
                    .ok_or_else(|| StoreError::Backend("retry delay overflow".to_owned()))?;
                Some(due)
            } else {
                None
            };
            Recorded {
                state: if parks {
                    PendingOpState::Pending
                } else {
                    PendingOpState::Failed
                },
                attempts,
                next_attempt_at,
                failure_class: Some(*class),
                detail: (parks && kind == Some(PendingOpKind::MailSubmit))
                    .then(|| NOTHING_WAS_SENT.to_owned()),
                keeps_hand_over: false,
            }
        }
        PendingOutcome::NeedsConfirmation { detail } => {
            let held = is_held_when_unknown(kind);
            Recorded {
                state: if held {
                    PendingOpState::NeedsConfirmation
                } else {
                    PendingOpState::Cancelled
                },
                attempts,
                next_attempt_at: None,
                failure_class: None,
                detail: Some(detail.clone()),
                keeps_hand_over: held,
            }
        }
    };
    Ok(recorded)
}

/// What an attempt whose worker is gone is recorded as.
///
/// That turns on one fact: whether the attempt had recorded that it was handing its write over
/// (`Store::record_hand_over`).
///
/// - An attempt that had **not** is a retryable failure, due at once. Nothing the server could act
///   on had been written, so closing the app while it connected costs a retry and nothing else.
/// - A send that **had** may be in front of its recipients. It awaits confirmation, which no claim
///   takes, exactly as a lost acknowledgement to the end of the message does.
/// - Any other write that **had** may have been made, so its outcome is unknown. Repeating it could
///   undo what another client did since, or store a draft twice.
#[must_use]
pub fn interrupted_outcome(kind: PendingOpKind, handed_over: bool) -> PendingOutcome {
    if !handed_over {
        return PendingOutcome::Failed {
            class: FailureClass::Retryable,
            retry_after: Some(engine_core::time::Duration::ZERO),
        };
    }
    let detail = if kind == PendingOpKind::MailSubmit {
        "the attempt ended after the message was handed to the server, so whether it was delivered \
         is unknown"
    } else {
        "the attempt ended after the change was handed to the server, so whether it was made is \
         unknown"
    };
    PendingOutcome::NeedsConfirmation {
        detail: detail.to_owned(),
    }
}

/// Whether the queue read lists an op of `kind` in `state`.
///
/// Every op that has not settled, and a send that settled `Failed`: that one is a message the
/// user wrote and that has not gone, so it stays in front of them until they send it again
/// (`retry_pending_op_now`) or withdraw it (`cancel_pending_op`).
#[must_use]
pub fn stays_listed(kind: Option<PendingOpKind>, state: PendingOpState) -> bool {
    !state.is_terminal()
        || (state == PendingOpState::Failed && kind == Some(PendingOpKind::MailSubmit))
}

/// Whether an op that settled still has its effect to show: a move, a permanent delete or a report
/// the server took, or may have taken ([`was_let_go`]). The store shows the message where it was
/// until a sync reads what became of it, so the op stays in
/// [`list_mail_edits`](crate::StoreRead::list_mail_edits) until then.
///
/// One that `changes_state` ([`StateEdit`](engine_core::write::StateEdit)) has been shown since it
/// was queued, and one refused or withdrawn has nothing to show.
#[must_use]
pub fn awaits_sync(
    kind: Option<PendingOpKind>,
    changes_state: bool,
    state: PendingOpState,
    detail: Option<&str>,
) -> bool {
    matches!(
        kind,
        Some(PendingOpKind::MailEdit | PendingOpKind::MailReport)
    ) && !changes_state
        && (state == PendingOpState::Succeeded || was_let_go(state, detail))
}

#[cfg(test)]
#[path = "settle_tests.rs"]
mod tests;
