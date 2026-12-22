//! Keeping a draft on the server through the outbox: storing one ([`put_draft_mail`])
//! and removing one ([`delete_draft_mail`]).
//!
//! The shared outbox discipline applies (see the module docs): durable op → claim →
//! provider call → record the outcome under the lease. Two things are particular to a
//! draft, and both follow from a draft being saved *repeatedly* rather than once.
//!
//! **A queued save supersedes the one before it.** Saving five times with no network
//! should leave the server one write to do, not five rounds of store-and-remove against a
//! folder the user is watching. So enqueuing withdraws any unsettled save already queued
//! for the same draft. One a worker is holding is left alone: its provider call may be
//! happening right now, and the resource key serialises the new op behind it anyway.
//!
//! **The op is named by what it would store.** The idempotency key carries a hash of the
//! payload, so saving the same text twice is one op (a genuine retry dedups) while an
//! edited draft is a new one. A key naming only the draft would collide with its own
//! previous save; a key naming the attempt would never dedup at all.

use core::time::Duration;

use engine_core::{
    ids::{AccountId, ProviderKey},
    mail::MessageMetadata,
    write::{IdempotencyKey, PendingOp, PendingOpId, PendingOpKind, ResourceKey},
};
use engine_provider::{Draft, Provider};
use engine_store::{PendingOpRow, PendingOpState, Store, StoreRead, WorkerId};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{changing, enqueue_and_claim_again, holding, write_applied, write_failed};
use crate::SyncError;

/// What a stored-draft op carries, and what the drainer reads back out of it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DraftPut {
    /// The draft to store.
    pub draft: Draft,
    /// The stored copy this one supersedes, if the draft has been saved before.
    #[serde(default)]
    pub replacing: Option<ProviderKey>,
    /// The metadata the stored draft carries. Defaulted so a payload serialized before this
    /// field still deserializes, and read from `keywords`, the keyword list a payload carried
    /// before [`MessageMetadata`].
    #[serde(default, alias = "keywords")]
    pub metadata: MessageMetadata,
}

/// The result of a successful draft save through the outbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PutDraftOutcome {
    /// The durable op that recorded the save.
    pub op: PendingOpId,
    /// The key the draft is now stored under.
    ///
    /// **Keep this, and pass it as `replacing` next time.** It is not necessarily the key
    /// that went in: three of the four adapters write a new message and remove the old, so
    /// the key moves (`providers.md`). A caller that assumes otherwise stores a second
    /// copy beside the first on the next save.
    pub key: ProviderKey,
    /// Of the metadata the save asked for, what the stored draft carries; see
    /// [`DraftReceipt::kept`](engine_provider::DraftReceipt::kept).
    ///
    /// Only this outcome carries it: a save the outbox drains later reports nothing, and the
    /// draft's keywords are then read from the next sync.
    pub kept: MessageMetadata,
}

/// Stores `draft` on the server through the outbox, superseding `replacing` and carrying
/// `metadata`, the whole of what the stored draft should carry.
///
/// # Errors
///
/// [`SyncError::Provider`] if the save failed (after recording it), [`SyncError::Queued`] if it
/// waits behind another write of the draft, [`SyncError::Store`] on a store failure, or
/// [`SyncError::Outbox`] if the payload could not be encoded.
#[allow(
    clippy::too_many_arguments,
    reason = "outbox lease parameters plus the draft, the copy it replaces and its metadata"
)]
pub async fn put_draft_mail<P, S>(
    provider: &P,
    store: &S,
    account: &AccountId,
    worker: WorkerId,
    ttl: Duration,
    draft: &Draft,
    replacing: Option<&ProviderKey>,
    metadata: &MessageMetadata,
) -> Result<PutDraftOutcome, SyncError>
where
    P: Provider,
    S: Store + StoreRead,
{
    let request = DraftPut {
        draft: draft.clone(),
        replacing: replacing.cloned(),
        metadata: metadata.clone(),
    };
    let payload = serde_json::to_value(&request)
        .map_err(|e| SyncError::Outbox(format!("encode draft put: {e}")))?;
    let resource = resource_key(draft)?;
    let idempotency = IdempotencyKey::new(format!(
        "put-draft:{}:{}",
        draft.message_id.as_str(),
        digest(&payload)
    ))
    .map_err(|e| SyncError::Outbox(e.to_string()))?;

    // Never the queued op this save is about to reuse: saving the same text twice is one op by
    // design. A held one is replaced whatever its text, whose words this save has too.
    withdraw_saves(store, account, &resource, |save| {
        save.state == PendingOpState::NeedsConfirmation || save.idempotency_key != idempotency
    })
    .await?;
    let op = PendingOp::new(
        idempotency,
        PendingOpKind::MailDraftPut,
        resource.clone(),
        payload,
    );
    let leased = loop {
        let claim = enqueue_and_claim_again(store, account, worker.clone(), ttl, op.clone()).await;
        match claim {
            // A save that was on its way before now waits again.
            Err(SyncError::Queued { op })
                if withdraw_saves(store, account, &resource, |save| save.id < op).await? => {}
            claim => break claim?,
        }
    };

    let put = provider.put_draft(
        account,
        &request.draft,
        request.replacing.as_ref(),
        &request.metadata,
    );
    let put = changing(
        store,
        &leased.lease,
        provider.connection_info().capabilities,
        put,
    );
    match holding(store, &leased.lease, ttl, put).await {
        Ok(receipt) => {
            write_applied(store, &leased, receipt.key.clone()).await?;
            Ok(PutDraftOutcome {
                op: leased.id,
                key: receipt.key,
                kept: receipt.kept,
            })
        }
        Err(err) => Err(write_failed(store, &leased, err).await),
    }
}

/// Removes the stored draft `key` through the outbox.
///
/// # Errors
///
/// [`SyncError::Provider`] if the removal failed (after recording it), [`SyncError::Queued`] if it
/// waits behind another write to the message, [`SyncError::Store`] on a store failure, or
/// [`SyncError::Outbox`] if the payload could not be encoded.
pub async fn delete_draft_mail<P, S>(
    provider: &P,
    store: &S,
    account: &AccountId,
    worker: WorkerId,
    ttl: Duration,
    key: &ProviderKey,
) -> Result<PendingOpId, SyncError>
where
    P: Provider,
    S: Store + StoreRead,
{
    let payload = serde_json::to_value(key)
        .map_err(|e| SyncError::Outbox(format!("encode draft delete: {e}")))?;
    let idempotency = IdempotencyKey::new(format!("delete-draft:{}", key.as_str()))
        .map_err(|e| SyncError::Outbox(e.to_string()))?;
    let resource = ResourceKey::new(format!("mail:{}", key.as_str()))
        .map_err(|e| SyncError::Outbox(e.to_string()))?;
    let leased = enqueue_and_claim_again(
        store,
        account,
        worker,
        ttl,
        PendingOp::new(
            idempotency,
            PendingOpKind::MailDraftDelete,
            resource,
            payload,
        ),
    )
    .await?;

    match holding(
        store,
        &leased.lease,
        ttl,
        changing(
            store,
            &leased.lease,
            provider.connection_info().capabilities,
            provider.delete_draft(account, key),
        ),
    )
    .await
    {
        Ok(()) => {
            write_applied(store, &leased, key.clone()).await?;
            Ok(leased.id)
        }
        Err(err) => Err(write_failed(store, &leased, err).await),
    }
}

/// The resource a draft's writes serialise on.
///
/// The same key a submission of that composition uses, so saving and sending the one
/// draft cannot run at once: whichever is claimed first holds the resource, and the other
/// waits rather than racing it.
fn resource_key(draft: &Draft) -> Result<ResourceKey, SyncError> {
    ResourceKey::new(format!("draft:{}", draft.message_id.as_str()))
        .map_err(|e| SyncError::Outbox(e.to_string()))
}

/// Withdraws the saves of the draft `resource` that `replaced` picks, for a write that has their
/// words: ones still queued, and ones held because nobody knows whether they were stored. Says
/// whether it withdrew any.
///
/// Only one no worker holds: a leased op's provider call may already be in flight, so
/// withdrawing it would claim to have stopped something that has gone. That one is left to
/// finish, and the resource key keeps the new write behind it.
pub(super) async fn withdraw_saves<S: Store + StoreRead>(
    store: &S,
    account: &AccountId,
    resource: &ResourceKey,
    replaced: impl Fn(&PendingOpRow) -> bool,
) -> Result<bool, SyncError> {
    let queued = store.list_pending_ops(account.clone()).await?;
    let mut withdrew = false;
    for row in queued.into_iter().filter(|row| {
        row.kind == Some(PendingOpKind::MailDraftPut)
            && &row.resource_key == resource
            && matches!(
                row.state,
                PendingOpState::Pending | PendingOpState::NeedsConfirmation
            )
            && replaced(row)
    }) {
        // A refusal is not a failure: the op settled or was claimed between the read and
        // here, and either way the new write has what the user has now.
        let refusal = store.cancel_pending_op(account.clone(), row.id).await?;
        withdrew |= refusal.is_none();
    }
    Ok(withdrew)
}

/// A short, stable digest of the payload, so the same save twice is the same op.
fn digest(payload: &serde_json::Value) -> String {
    let hash = Sha256::digest(payload.to_string().as_bytes());
    hash.iter().take(8).fold(String::new(), |mut hex, byte| {
        use core::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
        hex
    })
}
