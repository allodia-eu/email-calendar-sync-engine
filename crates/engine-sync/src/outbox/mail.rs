//! Mail writes: mutation ([`edit_mail`], or [`queue_mail_edit`] then [`send_mail_edit`]) and
//! reporting a message as junk / not junk / phishing ([`report_message`]). Submission is
//! `submit`'s.
//!
//! Both follow the shared outbox discipline (see the module docs): durable op → claim →
//! provider call → record the outcome under the lease.

use core::time::Duration;

use engine_core::{
    ids::{AccountId, ProviderKey},
    write::{IdempotencyKey, PendingOp, PendingOpId, PendingOpKind, ResourceKey, StateEdit},
};
use engine_provider::{MailEdit, MessageReport, Provider};
use engine_store::{ClaimRejection, PendingOpState, Store, StoreRead, WorkerId};

use super::{
    changing, holding, record_failure, turns::claim_in_turn, unclaimable, write_applied,
    write_failed,
};
use crate::SyncError;

/// The result of a successful mail edit through the outbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailEditOutcome {
    /// The durable op that recorded the edit.
    pub op: PendingOpId,
    /// The provider key the edit resolved to (the edited message; for a move, its
    /// source key — the next sync reconciles the destination copy).
    pub message_key: ProviderKey,
}

/// What became of an attempt to send a queued mail edit ([`send_mail_edit`]).
///
/// Distinguishes the two answers a caller acts on differently: the server has it, or it is
/// still coming. A refusal for good is neither, and is an error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MailEditSent {
    /// The server applied the edit.
    Applied(MailEditOutcome),
    /// Not this time, and still queued: the server refused for now (offline, rate limited, a
    /// timeout), another write to the same message held it or waits before it, or an earlier
    /// failure's backoff has not elapsed. [`drain_outbox`](super::drain_outbox) sends it later; a
    /// change of keywords or labels stays shown meanwhile.
    Queued {
        /// The durable op that will be sent.
        op: PendingOpId,
        /// How long the server asked to be left alone, when it said.
        retry_after: Option<engine_core::time::Duration>,
    },
}

/// The durable op for `edit`, idempotent by `idempotency`.
///
/// `idempotency` must be **unique per edit intent**: the store dedups by `(account, key)` across
/// every op state, so a key derived only from the target would wrongly collapse two distinct
/// edits of one message (mark-read then mark-unread) into one op. The op's `resource_key` is the
/// target message, so edits to one message run one at a time. A change of keywords, label
/// mailboxes or categories carries its [`StateEdit`], which the store shows from the moment the
/// op is queued.
///
/// # Errors
///
/// Returns [`SyncError::Outbox`] if the edit cannot be encoded, or if a change of mailboxes or
/// categories both adds and removes one value: providers settle that each their own way, so it
/// is refused before it is queued.
pub fn mail_edit_op(idempotency: &str, edit: &MailEdit) -> Result<PendingOp, SyncError> {
    let overlaps = match edit {
        MailEdit::SetMailboxes { add, remove, .. } => !add.is_disjoint(remove),
        MailEdit::SetCategories { add, remove, .. } => add
            .iter()
            .any(|added| remove.iter().any(|gone| gone.same_name(added.as_str()))),
        _ => false,
    };
    if overlaps {
        return Err(SyncError::Outbox(
            "a label change both adds and removes one label".to_owned(),
        ));
    }
    let payload = serde_json::to_value(edit)
        .map_err(|e| SyncError::Outbox(format!("encode mail edit: {e}")))?;
    let idempotency_key =
        IdempotencyKey::new(idempotency).map_err(|e| SyncError::Outbox(e.to_string()))?;
    let resource = resource_of(edit.target())?;
    let op = PendingOp::new(idempotency_key, PendingOpKind::MailEdit, resource, payload);
    Ok(match edit {
        MailEdit::SetKeywords {
            target,
            add,
            remove,
        } => op.with_state_edit(StateEdit::keywords(target.clone(), add, remove)),
        MailEdit::SetMailboxes {
            target,
            add,
            remove,
        } => op.with_state_edit(StateEdit::mailboxes(target.clone(), add, remove)),
        MailEdit::SetCategories {
            target,
            add,
            remove,
        } => op.with_state_edit(StateEdit::categories(target.clone(), add, remove)),
        MailEdit::MoveTo { .. } | MailEdit::Delete { .. } => op,
    })
}

/// The resource every write to the message `target` shares.
fn resource_of(target: &ProviderKey) -> Result<ResourceKey, SyncError> {
    ResourceKey::new(format!("mail:{}", target.as_str()))
        .map_err(|e| SyncError::Outbox(e.to_string()))
}

/// Queues `edit` durably and returns its op, without reaching the server.
///
/// The first half of [`edit_mail`], for a caller that shows the edit before it is sent: a
/// change of keywords or labels is in the store, and in every read of it, when this returns. Needs
/// no connection, so an edit made offline is queued the same way and goes out with the next
/// [`drain_outbox`](super::drain_outbox). See [`mail_edit_op`] for `idempotency`.
///
/// # Errors
///
/// Returns [`SyncError::Outbox`] if the edit cannot be encoded, or [`SyncError::Store`] on a
/// store failure.
pub async fn queue_mail_edit<S: Store>(
    store: &S,
    account: &AccountId,
    idempotency: &str,
    edit: &MailEdit,
) -> Result<PendingOpId, SyncError> {
    let op = mail_edit_op(idempotency, edit)?;
    Ok(store.enqueue_pending_op(account.clone(), op).await?)
}

/// Sends the queued edit `op` (`edit`, as queued) now: claim → provider `edit_mail` → record.
///
/// The second half of [`edit_mail`]. A write to the same message already in flight is waited out
/// (up to the driver's resource bound), because opening a message and archiving it puts the second
/// write inside the first's round trip. One that waits itself, for a retry or for the next drain,
/// goes first, and the answer is [`MailEditSent::Queued`] at once.
///
/// Three do not wait for an older one: a change of keywords or categories is sent before a move or
/// a report that waits, and a move takes the place of a move, a report or a deletion that waits,
/// which is withdrawn ([`WithdrawnOp`](super::WithdrawnOp) has every case).
///
/// A failure the outbox will retry is not an error: the op parks and the answer is
/// [`MailEditSent::Queued`]. Only a failure that settles the op (one no retry can fix, or the
/// last of its attempts) is returned, after the store has taken back what it showed; a
/// stale-target `Conflict` is self-correcting after a re-sync (`imap-smtp.md`).
///
/// An edit the server may have made, with no answer to say so, is returned as an error that
/// [requires confirmation](engine_provider::ProviderError::requires_confirmation). It is never sent
/// again, since another client may have changed the message since. What the store shows of it
/// stays until the next sync, which shows what the server holds.
///
/// # Errors
///
/// Returns [`SyncError::Provider`] if the server refused the edit for good, [`SyncError::Store`]
/// on a store failure, or [`SyncError::Outbox`] if the op is unknown or already settled.
pub async fn send_mail_edit<P, S>(
    provider: &P,
    store: &S,
    account: &AccountId,
    worker: WorkerId,
    ttl: Duration,
    op: PendingOpId,
    edit: &MailEdit,
) -> Result<MailEditSent, SyncError>
where
    P: Provider,
    S: Store + StoreRead,
{
    let resource = resource_of(edit.target())?;
    let leased = match claim_in_turn(store, account, worker, ttl, op, &resource).await? {
        Ok(leased) => leased,
        Err(
            ClaimRejection::Busy
            | ClaimRejection::Behind
            | ClaimRejection::Backoff
            | ClaimRejection::DependencyUnmet,
        ) => {
            return Ok(MailEditSent::Queued {
                op,
                retry_after: None,
            });
        }
        Err(reason @ (ClaimRejection::Unknown | ClaimRejection::Settled)) => {
            return Err(SyncError::Outbox(format!(
                "queued op {op:?} cannot be sent: {reason:?}"
            )));
        }
    };

    let edit = still_to_make(edit, leased.op.state_edit.as_ref());
    match holding(
        store,
        &leased.lease,
        ttl,
        changing(
            store,
            &leased.lease,
            provider.connection_info().capabilities,
            provider.edit_mail(account, &edit),
        ),
    )
    .await
    {
        Ok(receipt) => {
            write_applied(store, &leased, receipt.message_key.clone()).await?;
            Ok(MailEditSent::Applied(MailEditOutcome {
                op: leased.id,
                message_key: receipt.message_key,
            }))
        }
        Err(err) => {
            // As every driver: the provider's failure is the answer, recorded or not.
            let _ = record_failure(store, &leased, &err).await;
            // Parked or settled is the store's call (an attempt bound settles a retryable class
            // too), so ask it rather than reading the class here.
            if store.pending_op_state(op).await? == Some(PendingOpState::Pending) {
                Ok(MailEditSent::Queued {
                    op,
                    retry_after: err.retry_after(),
                })
            } else {
                Err(SyncError::Provider(err))
            }
        }
    }
}

/// Applies a [`MailEdit`] through the outbox in one call: [`queue_mail_edit`], then
/// [`send_mail_edit`]. The mail counterpart of
/// [`patch_calendar_event`](super::patch_calendar_event).
///
/// # Errors
///
/// As [`queue_mail_edit`] and [`send_mail_edit`].
#[allow(clippy::too_many_arguments)] // the provider, store, lease and edit an attempt needs
pub async fn edit_mail<P, S>(
    provider: &P,
    store: &S,
    account: &AccountId,
    worker: WorkerId,
    ttl: Duration,
    idempotency: &str,
    edit: &MailEdit,
) -> Result<MailEditSent, SyncError>
where
    P: Provider,
    S: Store + StoreRead,
{
    let op = queue_mail_edit(store, account, idempotency, edit).await?;
    send_mail_edit(provider, store, account, worker, ttl, op, edit).await
}

/// The result of a successful report through the outbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportOutcome {
    /// The durable op that recorded the report.
    pub op: PendingOpId,
    /// The provider key the report resolved to — the reported message. Where the move
    /// mints a new key (IMAP) this is the source key; the next sync of the destination
    /// reconciles the copy, exactly as for [`MailEditOutcome`].
    pub message_key: ProviderKey,
}

/// Reports `report.target` through the outbox: durable op → claim → provider
/// `report_message` → record. The reporting counterpart of [`edit_mail`].
///
/// `idempotency` is the caller-minted key that makes the enqueue idempotent, and must be
/// **unique per report intent** for the same reason it is on an edit: the store dedups by
/// `(account, key)` across every op state, so a key derived only from the target would
/// collapse "junk" and a later "not junk" on one message into a single op — which is
/// precisely the pair a user is most likely to perform in sequence, having reported the
/// wrong message.
///
/// The op's `resource_key` is the target message key, shared with [`edit_mail`], so a
/// report and an edit of the same message serialize against each other rather than racing.
///
/// A report the server may have taken, with no answer to say so, is returned as such and never
/// sent again, as an edit's is ([`send_mail_edit`]): the message may have been moved back since.
///
/// # Errors
///
/// Returns [`SyncError::Provider`] if the report fails (after recording it),
/// [`SyncError::Queued`] if it waits behind an earlier write to the message, for the next drain,
/// [`SyncError::Store`] on a store failure, or [`SyncError::Outbox`] if the request
/// cannot be encoded or the just-enqueued op is not claimable.
pub async fn report_message<P, S>(
    provider: &P,
    store: &S,
    account: &AccountId,
    worker: WorkerId,
    ttl: Duration,
    idempotency: &str,
    report: &MessageReport,
) -> Result<ReportOutcome, SyncError>
where
    P: Provider,
    S: Store + StoreRead,
{
    let payload = serde_json::to_value(report)
        .map_err(|e| SyncError::Outbox(format!("encode message report: {e}")))?;
    let idempotency_key =
        IdempotencyKey::new(idempotency).map_err(|e| SyncError::Outbox(e.to_string()))?;
    let resource = resource_of(&report.target)?;
    let kind = PendingOpKind::MailReport;
    let op = PendingOp::new(idempotency_key, kind, resource.clone(), payload);
    let op = store.enqueue_pending_op(account.clone(), op).await?;
    let leased = claim_in_turn(store, account, worker, ttl, op, &resource)
        .await?
        .map_err(|reason| unclaimable(op, kind, reason))?;

    match holding(
        store,
        &leased.lease,
        ttl,
        changing(
            store,
            &leased.lease,
            provider.connection_info().capabilities,
            provider.report_message(account, report),
        ),
    )
    .await
    {
        Ok(receipt) => {
            write_applied(store, &leased, receipt.message_key.clone()).await?;
            Ok(ReportOutcome {
                op: leased.id,
                message_key: receipt.message_key,
            })
        }
        Err(err) => Err(write_failed(store, &leased, err).await),
    }
}

/// `edit` as far as it is still to be made: `left` is the change its op carried when it was
/// claimed, which the store narrows by what later edits replaced.
pub(super) fn still_to_make(edit: &MailEdit, left: Option<&StateEdit>) -> MailEdit {
    let mut edit = edit.clone();
    let Some(left) = left else {
        return edit;
    };
    match &mut edit {
        MailEdit::SetKeywords { add, remove, .. } => {
            add.retain(|value| left.add.contains(value.as_str()));
            remove.retain(|value| left.remove.contains(value.as_str()));
        }
        MailEdit::SetMailboxes { add, remove, .. } => {
            add.retain(|value| left.add.contains(value.as_str()));
            remove.retain(|value| left.remove.contains(value.as_str()));
        }
        MailEdit::SetCategories { add, remove, .. } => {
            add.retain(|value| left.add.contains(value.as_str()));
            remove.retain(|value| left.remove.contains(value.as_str()));
        }
        MailEdit::MoveTo { .. } | MailEdit::Delete { .. } => {}
    }
    edit
}
