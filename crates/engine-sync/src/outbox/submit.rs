//! Sending a message: the inline driver ([`submit_mail`]) and the one attempt it shares with
//! the drainer.
//!
//! A send is never lost and never delivered twice, whatever happens to the process during it
//! (`store-and-sync.md` → "A send survives its process"). Three things here make that so:
//!
//! - the op is durable before anything else, so a send the process never got to is still queued;
//! - the provider records the hand-over through the outbox immediately before the first byte that
//!   could deliver the message ([`StoreHandOver`]), so whoever recovers an interrupted attempt
//!   knows which side of that line it ended on;
//! - the lease is renewed for as long as the attempt runs ([`super::holding`]), so no other worker
//!   recovers an attempt that is merely slow.

use core::time::Duration;
use std::collections::BTreeSet;

use engine_core::{
    ids::{AccountId, MessageIdHeader, ProviderKey},
    mail::{Keyword, MessageMetadata},
    write::{IdempotencyKey, PendingOp, PendingOpId, PendingOpKind, PendingOutcome, ResourceKey},
};
use engine_provider::{
    Draft, HandOver, HandOverLog, MailEdit, Provider, ProviderError, SentCopy, SubmissionReceipt,
};
use engine_store::{
    ClaimRejection, LeasedPendingOp, OpLease, PendingOpState, Store, StoreError, StoreRead,
    WorkerId,
};

use super::{claim_waiting, holding, unclaimable};
use crate::{SyncError, recipients, sent_copies};

/// The result of a successful submission through the outbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmitOutcome {
    /// The durable op that recorded the send.
    pub op: PendingOpId,
    /// The provider key of the sent message (for reconciliation/threading).
    pub email_key: ProviderKey,
    /// The `Message-ID` that was sent.
    pub message_id: MessageIdHeader,
    /// What became of the sender's own copy.
    ///
    /// A delivered message whose copy was **not** filed still completes the op — the mail
    /// has gone, and re-sending it would be far worse than a missing copy — so the op state
    /// cannot carry this and the outcome is the only place the fact survives. A caller that
    /// ignores it drops it for good: nothing later can rediscover a copy that was never
    /// written to the server.
    pub sent_copy: SentCopy,
    /// Of the draft's [`Draft::sent_copy_metadata`], what the filed copy carries; see
    /// [`SubmissionReceipt::sent_copy_kept`](engine_provider::SubmissionReceipt::sent_copy_kept).
    ///
    /// Like [`Self::sent_copy`], only this outcome carries it: a send the outbox drains
    /// later reports nothing, and the copy's keywords are then read from the next sync.
    ///
    /// Empty on an adapter that keeps them after the send
    /// ([`Capabilities::sent_copy_keywords_deferred`](engine_provider::Capabilities::sent_copy_keywords_deferred)):
    /// the outbox has queued an edit for them instead, and whether it landed is read from sync.
    pub sent_copy_kept: MessageMetadata,
}

/// The outbox's record of a hand-over: [`Store::record_hand_over`] under the attempt's lease.
pub(super) struct StoreHandOver<'a, S> {
    store: &'a S,
    lease: &'a OpLease,
}

#[async_trait::async_trait]
impl<S: Store> HandOverLog for StoreHandOver<'_, S> {
    async fn record_hand_over(&self) -> Result<(), String> {
        self.store
            .record_hand_over(self.lease)
            .await
            .map_err(|err| err.to_string())
    }
}

/// What one attempt at a claimed send came to, with its outcome recorded under the lease.
pub(super) enum Attempt {
    /// Delivered, and recorded `Succeeded`.
    Delivered(SubmissionReceipt),
    /// Delivered: no answer said so, but its copy is in Sent under this key, and the op is
    /// recorded `Succeeded`.
    Found(SentCopyFound),
    /// The server refused it, or it never reached the server: recorded `Failed`, which the
    /// store parks for a retry or settles.
    Refused(ProviderError),
    /// It may have been delivered: recorded `NeedsConfirmation`, never retried.
    Unknown(ProviderError),
    /// The outcome could not be recorded, because the op is no longer this attempt's:
    /// another worker recovered it while this one was cut off, and the host has since
    /// answered for it. What the attempt saw is carried for the caller.
    Superseded(Result<SubmissionReceipt, ProviderError>),
}

/// The stored copy that shows a send whose answer was lost was delivered.
pub(super) struct SentCopyFound {
    pub(super) key: ProviderKey,
    /// The keywords the copy carries.
    keywords: BTreeSet<Keyword>,
}

/// Looks for the copy of the send `op`, just parked, among what the store holds in Sent.
///
/// After the op is parked rather than before: a sync that stores the copy from then on finds the
/// op waiting. A failed read leaves it waiting, for the next mail pass to look again.
async fn found_in_sent<S: Store + StoreRead>(
    store: &S,
    account: &AccountId,
    op: PendingOpId,
) -> Option<SentCopyFound> {
    let sent = recipients::sent_mailboxes(store, account).await.ok()?;
    let mut settled = sent_copies::settle_by_stored_copies(store, account, &sent)
        .await
        .ok()?;
    let copy = settled.remove(&op)?;
    Some(SentCopyFound {
        key: copy.mail.key,
        keywords: copy.keywords.into_iter().collect(),
    })
}

/// Runs one attempt at the send `leased` holds: the provider call, under a hand-over recorded
/// through the outbox and a lease renewed until it returns, then the outcome recorded.
pub(super) async fn attempt<P, S>(
    provider: &P,
    store: &S,
    account: &AccountId,
    leased: &LeasedPendingOp,
    draft: &Draft,
    ttl: Duration,
) -> Result<Attempt, SyncError>
where
    P: Provider,
    S: Store + StoreRead,
{
    let log = StoreHandOver {
        store,
        lease: &leased.lease,
    };
    let hand_over = HandOver::new(&log);
    let sent = holding(
        store,
        &leased.lease,
        ttl,
        provider.submit_email(account, draft, &hand_over),
    )
    .await;
    let outcome = match &sent {
        Ok(receipt) => PendingOutcome::Succeeded {
            provider_key: receipt.email_key.clone(),
        },
        // An ambiguous send is parked for confirmation, never recorded as a retryable
        // failure: the outbox must not risk putting it in front of its recipients twice.
        Err(err) if err.requires_confirmation() => PendingOutcome::NeedsConfirmation {
            detail: err.detail().to_owned(),
        },
        Err(err) => PendingOutcome::Failed {
            class: err.class(),
            retry_after: err.retry_after(),
        },
    };
    match store.mark_pending_op(&leased.lease, outcome).await {
        Ok(()) => {}
        Err(StoreError::StaleLease) => return Ok(Attempt::Superseded(sent)),
        // Delivered, or it may have been: a store error would read as "not sent".
        Err(err)
            if sent
                .as_ref()
                .map_or_else(ProviderError::requires_confirmation, |_| true) =>
        {
            return Err(SyncError::Unrecorded(err));
        }
        Err(err) => return Err(err.into()),
    }
    Ok(match sent {
        Ok(receipt) => {
            record_deferred_keywords(provider, store, account, draft, &receipt).await;
            Attempt::Delivered(receipt)
        }
        Err(err) if err.requires_confirmation() => {
            match found_in_sent(store, account, leased.id).await {
                Some(found) => Attempt::Found(found),
                None => Attempt::Unknown(err),
            }
        }
        Err(err) => Attempt::Refused(err),
    })
}

/// Records the edit that keeps `draft`'s sent-copy keywords, on an adapter that keeps them
/// after the send rather than within it
/// ([`Capabilities::sent_copy_keywords_deferred`](engine_provider::Capabilities::sent_copy_keywords_deferred)).
///
/// Queued, not sent: the send's answer does not wait for the copy to appear, and the drainer
/// applies the edit, retrying on the store's schedule while the adapter says the copy is not
/// there yet. Idempotent by the `Message-ID`, so a send reported twice records it once. A store
/// failure here is not the send's: the message has gone and its op is settled, so it only
/// leaves the keywords off the copy, which sync shows.
async fn record_deferred_keywords<P, S>(
    provider: &P,
    store: &S,
    account: &AccountId,
    draft: &Draft,
    receipt: &SubmissionReceipt,
) where
    P: Provider,
    S: Store,
{
    if !provider
        .connection_info()
        .capabilities
        .sent_copy_keywords_deferred()
        || !receipt.sent_copy.is_filed()
    {
        return;
    }
    let wanted: BTreeSet<Keyword> = draft
        .sent_copy_metadata
        .keywords
        .difference(&receipt.sent_copy_kept.keywords)
        .cloned()
        .collect();
    if wanted.is_empty() {
        return;
    }
    let edit = MailEdit::SetKeywords {
        target: receipt.email_key.clone(),
        add: wanted,
        remove: BTreeSet::new(),
    };
    let idempotency = format!("sent-copy-keywords:{}", draft.message_id.as_str());
    let _ = super::queue_mail_edit(store, account, &idempotency, &edit).await;
}

/// What the caller is told where the message's op cannot be claimed: that the message may have
/// been sent, where an earlier attempt at it delivered it, may have, or is still running.
async fn not_sent_again<S: StoreRead>(
    store: &S,
    op: PendingOpId,
    reason: ClaimRejection,
) -> Result<SyncError, SyncError> {
    Ok(match store.pending_op_state(op).await? {
        Some(
            PendingOpState::NeedsConfirmation
            | PendingOpState::Succeeded
            | PendingOpState::InFlight,
        ) => SyncError::Provider(ProviderError::needs_confirmation(
            "an earlier send of this message was accepted or may have been; it was not sent again",
        )),
        _ => unclaimable(op, reason),
    })
}

/// Sends `draft` through the outbox: durable op → claim → provider submit → record.
///
/// On a provider failure the op is recorded `Failed` (with the failure class) or, when the
/// message may have been delivered, `NeedsConfirmation`, and the error is returned. Where the
/// store already holds the message's copy in Sent, it was delivered and the send succeeds. A failed
/// send stays in the outbox's queue for the host to send again or withdraw.
///
/// # Errors
///
/// Returns [`SyncError::Provider`] if the send fails (after recording it), or if an earlier send
/// of the same message went or may have gone (it is then not sent again, and the error
/// [`requires_confirmation`](ProviderError::requires_confirmation)),
/// [`SyncError::Unrecorded`] if the message was delivered, or may have been, and that could
/// not be recorded, [`SyncError::Store`] on any other store failure, or
/// [`SyncError::Outbox`] if the draft cannot be encoded or the just-enqueued op is not
/// claimable.
pub async fn submit_mail<P, S>(
    provider: &P,
    store: &S,
    account: &AccountId,
    worker: WorkerId,
    ttl: Duration,
    draft: &Draft,
) -> Result<SubmitOutcome, SyncError>
where
    P: Provider,
    S: Store + StoreRead,
{
    // Durable record first: the draft as a pending op, idempotent by Message-ID.
    let payload =
        serde_json::to_value(draft).map_err(|e| SyncError::Outbox(format!("encode draft: {e}")))?;
    let message_id = draft.message_id.as_str();
    let idempotency = IdempotencyKey::new(format!("submit:{message_id}"))
        .map_err(|e| SyncError::Outbox(e.to_string()))?;
    let resource = ResourceKey::new(format!("draft:{message_id}"))
        .map_err(|e| SyncError::Outbox(e.to_string()))?;
    let op = PendingOp::new(idempotency, PendingOpKind::MailSubmit, resource, payload);
    let op = store.enqueue_pending_op(account.clone(), op).await?;
    let leased = match claim_waiting(store, account, worker, ttl, op).await? {
        Ok(leased) => leased,
        Err(reason) => return Err(not_sent_again(store, op, reason).await?),
    };

    let receipt = match attempt(provider, store, account, &leased, draft, ttl).await? {
        Attempt::Delivered(receipt) | Attempt::Superseded(Ok(receipt)) => receipt,
        Attempt::Found(found) => {
            let wanted = &draft.sent_copy_metadata.keywords;
            let kept = wanted.intersection(&found.keywords).cloned().collect();
            return Ok(SubmitOutcome {
                op: leased.id,
                email_key: found.key,
                message_id: draft.message_id.clone(),
                sent_copy: SentCopy::Filed,
                sent_copy_kept: MessageMetadata::default().with_keywords(kept),
            });
        }
        Attempt::Refused(err) | Attempt::Unknown(err) | Attempt::Superseded(Err(err)) => {
            return Err(SyncError::Provider(err));
        }
    };
    Ok(SubmitOutcome {
        op: leased.id,
        email_key: receipt.email_key,
        message_id: receipt.message_id,
        sent_copy: receipt.sent_copy,
        sent_copy_kept: receipt.sent_copy_kept,
    })
}
