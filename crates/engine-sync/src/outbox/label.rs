//! Changes to an account's list of labels through the outbox: durable op, the provider call,
//! the outcome, and a fresh read of the list into the store.
//!
//! The payload is the [`LabelChange`] the host asked for. A change to one label serialises on
//! that label, so a second change to it waits for the first; creates share one resource,
//! because nothing yet names the label they make.

use core::time::Duration;

use engine_core::{
    ids::{AccountId, ProviderKey},
    mail::LabelId,
    write::{IdempotencyKey, PendingOp, PendingOpId, PendingOpKind, PendingOutcome, ResourceKey},
};
use engine_provider::{LabelChange, LabelReceipt, Provider, ProviderError};
use engine_store::{LeasedPendingOp, Store, WorkerId};

use super::{enqueue_and_claim, record_failure};
use crate::{SyncError, labels::refresh_labels};

/// The resource every create serialises on.
const LIST_RESOURCE: &str = "labels";

/// The result of a label change that went through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelEditOutcome {
    /// The durable op that recorded the change.
    pub op: PendingOpId,
    /// The label after the change: the one created, the renamed one (a new id on an account
    /// where a label is its name), or `None` after a delete.
    pub label: Option<LabelId>,
}

/// Changes the account's list of labels through the outbox: durable op, claim, provider
/// `change_label`, record, then the account's list is read again into the store so a host sees
/// the result at once.
///
/// `idempotency` must be unique per change the user made, as for
/// [`edit_mailbox`](super::edit_mailbox). A change the account's labels cannot hold
/// ([`LabelChange::check`]) is refused before anything is queued. A retryable failure parks the
/// op for [`drain_outbox`](super::drain_outbox).
///
/// # Errors
///
/// Returns [`SyncError::Provider`] if the provider keeps no labels, refuses the change before
/// it is queued, or fails it (after recording it); [`SyncError::Store`] on a store failure; or
/// [`SyncError::Outbox`] if the change cannot be encoded or the just-enqueued op is not
/// claimable.
pub async fn edit_label<P, S>(
    provider: &P,
    store: &S,
    account: &AccountId,
    worker: WorkerId,
    ttl: Duration,
    idempotency: &str,
    change: &LabelChange,
) -> Result<LabelEditOutcome, SyncError>
where
    P: Provider,
    S: Store,
{
    let labels = provider
        .mail_labels()
        .ok_or_else(|| SyncError::Provider(unsupported()))?;
    change
        .check(&labels.label_support(account))
        .map_err(SyncError::Provider)?;
    let payload = serde_json::to_value(change)
        .map_err(|e| SyncError::Outbox(format!("encode label change: {e}")))?;
    let idempotency_key =
        IdempotencyKey::new(idempotency).map_err(|e| SyncError::Outbox(e.to_string()))?;
    let resource =
        ResourceKey::new(resource_of(change)).map_err(|e| SyncError::Outbox(e.to_string()))?;
    let leased = enqueue_and_claim(
        store,
        account,
        worker,
        ttl,
        PendingOp::new(idempotency_key, PendingOpKind::LabelEdit, resource, payload),
    )
    .await?;

    match run(provider, store, account, &leased, change).await? {
        Ok(label) => Ok(LabelEditOutcome {
            op: leased.id,
            label,
        }),
        Err(err) => Err(SyncError::Provider(err)),
    }
}

/// Runs one claimed label change and records its outcome under the lease: the half the inline
/// driver and the drainer share. A success also refreshes the stored list.
///
/// The outer `Result` is the store; the inner one is the provider's answer, already recorded
/// against the op either way.
pub(super) async fn run<P, S>(
    provider: &P,
    store: &S,
    account: &AccountId,
    leased: &LeasedPendingOp,
    change: &LabelChange,
) -> Result<Result<Option<LabelId>, ProviderError>, SyncError>
where
    P: Provider,
    S: Store,
{
    match attempt(provider, account, change).await {
        Ok(LabelReceipt { label, .. }) => {
            store
                .mark_pending_op(
                    &leased.lease,
                    PendingOutcome::Succeeded {
                        provider_key: settled_key(change, label.as_ref()),
                    },
                )
                .await?;
            // The change is made and recorded; a list that cannot be read now is read at the
            // next sync.
            let _ = refresh_labels(provider, store, account).await;
            Ok(Ok(label))
        }
        Err(err) => {
            record_failure(store, leased, &err).await?;
            Ok(Err(err))
        }
    }
}

/// Checks the change against what the account holds now, then sends it.
async fn attempt<P: Provider>(
    provider: &P,
    account: &AccountId,
    change: &LabelChange,
) -> Result<LabelReceipt, ProviderError> {
    let labels = provider.mail_labels().ok_or_else(unsupported)?;
    change.check(&labels.label_support(account))?;
    labels.change_label(account, change).await
}

fn unsupported() -> ProviderError {
    ProviderError::invalid_state("this account keeps no labels to change")
}

/// The resource a change serialises on: its label, or the list for a create.
pub(crate) fn resource_of(change: &LabelChange) -> String {
    change.target().map_or_else(
        || LIST_RESOURCE.to_owned(),
        |target| format!("label:{target}"),
    )
}

/// The key the outbox records a settled change under: the label it resolved to, else the one it
/// named, else the list.
fn settled_key(change: &LabelChange, label: Option<&LabelId>) -> ProviderKey {
    let text = label
        .or_else(|| change.target())
        .map_or_else(|| LIST_RESOURCE.to_owned(), ToString::to_string);
    ProviderKey::new(text).expect("a label id's text is never empty")
}
