//! Outbox-mediated writes: mail submission and edits ([`mail`]), and calendar writes
//! ([`calendar`]).
//!
//! Every write is **durable before any provider side effect** (`north-star.md` Write
//! Contract): the driver records a [`PendingOp`] carrying the request, claims it under a
//! fenced [`OpLease`](engine_store::OpLease) (the shared [`enqueue_and_claim`]), performs
//! the provider call, and records the outcome under that lease. Mail stamps the generated
//! `Message-ID` so the sent copy reconciles when it later syncs back; a calendar write
//! records the event key so the next sync reconciles the new revision.
//!
//! **The payload is the intent, not the rendered bytes.** A calendar patch stores the
//! `EventEdit` — which occurrence, and what changed — rather than the document it produced,
//! so a retry after a conflict can re-apply it to a *freshly fetched* base instead of
//! re-sending an edit built on a copy the server has moved past. Which adapter renders it,
//! and how, is not the outbox's business.
//!
//! These are the thin per-op drivers — one op, claimed and resolved inline. The background
//! worker that drains the outbox and honours `depends_on` chains is the later orchestrator.

mod calendar;
mod contact;
mod drafts;
mod drain;
mod drain_ops;
mod drain_report;
mod label;
mod mail;
mod mailbox;
mod mailbox_plan;
mod precedence;
mod removal;
mod sent_keywords;
mod submit;
mod turns;

use core::time::Duration;

pub use calendar::{
    CalendarWriteOutcome, create_calendar_event, delete_calendar_event, patch_calendar_event,
    put_calendar_document, rsvp_calendar_event,
};
pub use contact::{ContactWriteOutcome, create_contact, delete_contact, patch_contact};
pub use drafts::{DraftPut, PutDraftOutcome, delete_draft_mail, put_draft_mail};
pub use drain::{DrainOutcome, DrainReport, DrainedOp, WithdrawnOp, drain_outbox};
pub use engine_core::mail::{MailboxNameError, validate_mailbox_name};
use engine_core::{
    ids::AccountId,
    write::{IdempotencyKey, PendingOp, PendingOpId, PendingOpKind, PendingOutcome},
};
use engine_provider::{Capabilities, HandOver, ProviderResult, recording_changes};
use engine_store::{
    ClaimRejection, LeaseRequest, LeasedPendingOp, OpLease, PendingOpClaim, PendingOpState, Store,
    StoreError, StoreRead, WorkerId, is_drained,
};
#[cfg(test)]
pub(crate) use label::resource_of as label_resource;
pub use label::{LabelEditOutcome, edit_label};
pub use mail::{
    MailEditOutcome, MailEditSent, ReportOutcome, edit_mail, mail_edit_op, queue_mail_edit,
    report_message, send_mail_edit,
};
pub use mailbox::{MailboxEditOutcome, edit_mailbox};
pub use mailbox_plan::{MailboxChange, MailboxPlace};
pub use removal::{QueuedRemoval, queued_removal};
use submit::StoreHandOver;
pub use submit::{SubmitOutcome, submit_mail};
// Tokio's own `Instant`, so the wait's bound holds under a paused test clock too.
use tokio::time::Instant;

use crate::SyncError;

/// How long a driver waits for another op to release the resource it needs.
///
/// Writes to one resource serialize, so a driver whose resource is in flight must wait
/// rather than give up: a host marks a message read on open and archives it a moment
/// later, and the archive arrives inside the mark-read's round trip. The bound is an
/// upper limit on one provider round trip, not an expected wait — the common case
/// clears in one poll. It is measured as **elapsed** time rather than as a count of
/// polls, because each poll also costs a store round trip: on a device where a sync is
/// committing, that round trip waits on the writer and dwarfs [`RESOURCE_POLL`], so
/// counting polls would hold the caller for a multiple of this bound. Past it the op
/// stays durably enqueued and the caller is told which condition refused it.
const RESOURCE_WAIT: Duration = Duration::from_secs(10);

/// How often the wait re-asks the store: one targeted claim per poll.
const RESOURCE_POLL: Duration = Duration::from_millis(25);

/// Durably records `op` (idempotent by its key) and claims it under a fenced lease,
/// returning the leased op ready to resolve. The shared head of every outbox driver
/// (`store-and-sync.md`): enqueue → claim, with the same fencing discipline as sync.
///
/// This is the **thin inline** primitive (the precedent `submit_mail` established): it
/// enqueues an op and claims it *right now* to resolve it in the same call. It claims
/// that op **by id**, so it leases nothing it will not resolve and nothing older can
/// starve it; a resource another op holds in flight is waited out up to
/// [`RESOURCE_WAIT`]. It is still not the background outbox worker: it runs only at the
/// moment of the enqueue, so an op it could not claim stays enqueued for
/// [`drain_outbox`], and one behind an older op that waits is left to it at once
/// ([`SyncError::Queued`]).
async fn enqueue_and_claim<S: Store>(
    store: &S,
    account: &AccountId,
    worker: WorkerId,
    ttl: Duration,
    op: PendingOp,
) -> Result<LeasedPendingOp, SyncError> {
    let kind = op.kind;
    let op_id = store.enqueue_pending_op(account.clone(), op).await?;
    claim_waiting(store, account, worker, ttl, op_id, None)
        .await?
        .map_err(|reason| unclaimable(op_id, kind, reason))
}

/// What a driver answers where its own op, of `kind`, could not be claimed: that it is queued,
/// where a drain will send it.
fn unclaimable(op: PendingOpId, kind: PendingOpKind, reason: ClaimRejection) -> SyncError {
    let waits = match reason {
        ClaimRejection::Busy
        | ClaimRejection::Behind
        | ClaimRejection::Backoff
        | ClaimRejection::DependencyUnmet => true,
        ClaimRejection::Unknown | ClaimRejection::Settled => false,
    };
    if waits && is_drained(Some(kind)) {
        return SyncError::Queued { op };
    }
    SyncError::Outbox(format!("enqueued op {op:?} was not claimable: {reason:?}"))
}

/// Claims op `op_id` by id, in the turn of the older op `turn` if there is one
/// ([`LeaseRequest::in_turn_of`]), waiting out a resource another op holds for up to
/// [`RESOURCE_WAIT`]; any other refusal, or a resource still held past it, is returned for the
/// caller to act on. An older op that waits itself is not waited for: it may take hours.
async fn claim_waiting<S: Store>(
    store: &S,
    account: &AccountId,
    worker: WorkerId,
    ttl: Duration,
    op_id: PendingOpId,
    turn: Option<PendingOpId>,
) -> Result<Result<LeasedPendingOp, ClaimRejection>, SyncError> {
    let deadline = Instant::now() + RESOURCE_WAIT;
    loop {
        let req = LeaseRequest::new(worker.clone(), ttl).in_turn_of(turn);
        match store.claim_pending_op(account.clone(), op_id, req).await? {
            PendingOpClaim::Leased(leased) => return Ok(Ok(*leased)),
            PendingOpClaim::Refused(ClaimRejection::Busy) if Instant::now() < deadline => {
                tokio::time::sleep(RESOURCE_POLL).await;
            }
            PendingOpClaim::Refused(reason) => return Ok(Err(reason)),
        }
    }
}

/// Runs `work` while renewing `lease` every third of `ttl`, and stops renewing when it
/// returns.
///
/// An attempt can outlast any fixed lease: a large upload on a slow line, a server that takes
/// minutes to accept a message. Without renewal its lease lapses mid-attempt and another
/// worker (a second drain, another process on the same store) recovers the op under it. A
/// renewal refused as stale means that happened anyway (the process was suspended past its
/// lease, say), and the attempt carries on: the hand-over record decides what it may still do,
/// and the store refuses what it may not. A renewal that fails for any other reason is tried
/// again at the next tick, which is still well inside the lease.
pub(crate) async fn holding<S: Store, F: Future>(
    store: &S,
    lease: &OpLease,
    ttl: Duration,
    work: F,
) -> F::Output {
    let renew = async {
        let every = ttl / 3;
        loop {
            tokio::time::sleep(every).await;
            if let Err(StoreError::StaleLease) = store.renew_pending_op_lease(lease, ttl).await {
                return core::future::pending::<core::convert::Infallible>().await;
            }
        }
    };
    tokio::select! {
        biased;
        done = work => done,
        never = renew => match never {},
    }
}

/// Makes `call`, one write of a provider with `capabilities` that sends no message, with its
/// hand-over recorded under `lease`: where the adapter says its first change leaves, or before
/// the call for one that does not say
/// ([`with_changes_recorded`](Capabilities::with_changes_recorded)).
///
/// A write cut off before the record is made again; one cut off after it may have been made, and
/// is not (`engine_store::interrupted_outcome`).
///
/// # Errors
///
/// The provider's, or a retryable failure where the hand-over could not be recorded; the change
/// was then not sent.
async fn changing<S: Store, T>(
    store: &S,
    lease: &OpLease,
    capabilities: Capabilities,
    call: impl Future<Output = ProviderResult<T>>,
) -> ProviderResult<T> {
    let log = StoreHandOver { store, lease };
    let hand_over = HandOver::new(&log);
    if !capabilities.changes_recorded() {
        hand_over.commit().await?;
    }
    recording_changes(&hand_over, call).await
}

/// Claims the op `op` describes, queuing it again where the last op of its key ended without the
/// write being made for certain: it was refused, withdrawn or let go. A driver that mints its key
/// from what it writes needs this, or the same write asked for again would only find the old op.
async fn enqueue_and_claim_again<S: Store + StoreRead>(
    store: &S,
    account: &AccountId,
    worker: WorkerId,
    ttl: Duration,
    mut op: PendingOp,
) -> Result<LeasedPendingOp, SyncError> {
    loop {
        let id = store
            .enqueue_pending_op(account.clone(), op.clone())
            .await?;
        match store.pending_op_state(id).await? {
            Some(PendingOpState::Failed | PendingOpState::Cancelled) => {
                let key = format!("{}:after-{}", op.idempotency_key.as_str(), id.get());
                op.idempotency_key =
                    IdempotencyKey::new(key).map_err(|e| SyncError::Outbox(e.to_string()))?;
            }
            _ => {
                return claim_waiting(store, account, worker, ttl, id, None)
                    .await?
                    .map_err(|reason| unclaimable(id, op.kind, reason));
            }
        }
    }
}

/// Records a failed write with its classification and backoff hint, or as unknown where the
/// server may have made the change
/// ([`requires_confirmation`](engine_provider::ProviderError::requires_confirmation)).
///
/// An unknown write is never run again: another client may have changed the same thing since, and
/// a create would be made twice. The store lets the op go, or holds it where it carries the user's
/// own words (`engine_store::is_held_when_unknown`).
async fn record_failure<S: Store>(
    store: &S,
    leased: &LeasedPendingOp,
    err: &engine_provider::ProviderError,
) -> Result<(), SyncError> {
    let outcome = if err.requires_confirmation() {
        PendingOutcome::NeedsConfirmation {
            detail: err.detail().to_owned(),
        }
    } else {
        PendingOutcome::Failed {
            class: err.class(),
            retry_after: err.retry_after(),
        }
    };
    store.mark_pending_op(&leased.lease, outcome).await?;
    Ok(())
}

/// Records a write the provider applied, as having resolved to
/// `provider_key`.
///
/// A failure to record it is [`SyncError::Unrecorded`], never [`SyncError::Store`]: the change
/// is on the server, and a store error would tell the caller it was not. The op is left to
/// recovery, which finds it as an interrupted attempt.
async fn write_applied<S: Store>(
    store: &S,
    leased: &LeasedPendingOp,
    provider_key: engine_core::ids::ProviderKey,
) -> Result<(), SyncError> {
    store
        .mark_pending_op(&leased.lease, PendingOutcome::Succeeded { provider_key })
        .await
        .map_err(SyncError::Unrecorded)
}

/// Records a write's failure, and returns what the caller is told: the
/// provider's failure, whether or not recording it succeeded.
///
/// A store error in its place would lose what the caller acts on (a conflict to refetch
/// after, an instant to wait for, credentials to renew), and for a write whose outcome is
/// unknown it would say nothing was applied. A failed record leaves the op to recovery, which
/// finds it as an interrupted attempt.
async fn write_failed<S: Store>(
    store: &S,
    leased: &LeasedPendingOp,
    err: engine_provider::ProviderError,
) -> SyncError {
    let _ = record_failure(store, leased, &err).await;
    SyncError::Provider(err)
}
