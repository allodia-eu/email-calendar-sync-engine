//! Changes to an account's list of labels through the outbox: durable op, the provider call,
//! the outcome, and the store brought up to date with what the account now holds.
//!
//! The payload is the [`LabelChange`] the host asked for. Every change to one account's labels
//! serialises on one resource: a rename makes a new label of its own, and a create racing a
//! rename onto the same name must see the rename's result.

use core::time::Duration;

use engine_core::{
    ids::{AccountId, ProviderKey},
    mail::{Label, LabelId, LabelSupport},
    write::{IdempotencyKey, PendingOp, PendingOpId, PendingOpKind, ResourceKey},
};
use engine_provider::{LabelChange, LabelReceipt, Provider, ProviderError};
use engine_store::{LabelRewrite, LeasedPendingOp, OpLease, Store, StoreRead, WorkerId};

use super::{changing, holding, record_failure, turns::claim_in_turn, unclaimable, write_applied};
use crate::{SyncError, labels::refresh_labels};

/// The resource every change to one account's labels serialises on.
const LIST_RESOURCE: &str = "labels";

/// The result of a label change that went through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelEditOutcome {
    /// The durable op that recorded the change.
    pub op: PendingOpId,
    /// The label after the change: the one created, the renamed one (a new id on an account
    /// where a label is its name), or `None` after a delete.
    pub label: Option<LabelId>,
    /// Whether the store now shows the change: the list read again, and a renamed or deleted
    /// keyword or category rewritten on the stored messages. `false` when that failed after the
    /// account applied the change, which stands; the next sync pass brings the store up to date.
    pub labels_refreshed: bool,
}

/// Changes the account's list of labels through the outbox: durable op, claim, provider
/// `change_label`, record, then the store is brought up to date so a host sees the result at
/// once.
///
/// `idempotency` must be unique per change the user made, as for
/// [`edit_mailbox`](super::edit_mailbox). Before anything is queued, a change the account's
/// labels cannot hold ([`LabelChange::check`]) is refused, and so is a create or a rename onto
/// a name another label of a listed account already has, ignoring case, as a conflict. A
/// retryable failure parks the op for [`drain_outbox`](super::drain_outbox). A waiting change that
/// this one replaces, the same label's older name say, is withdrawn.
///
/// # Errors
///
/// Returns [`SyncError::Provider`] if the provider keeps no labels, refuses the change before
/// it is queued, or fails it (after recording it); [`SyncError::Queued`] if it waits behind an
/// earlier change to the account's labels, for the next drain; [`SyncError::Store`] on a store
/// failure before the provider is asked; [`SyncError::Unrecorded`] if the account applied the
/// change and the outcome could not be recorded; or [`SyncError::Outbox`] if the change cannot be
/// encoded or the just-enqueued op is not claimable.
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
    S: Store + StoreRead,
{
    let labels = provider
        .mail_labels()
        .ok_or_else(|| SyncError::Provider(unsupported()))?;
    let support = labels.label_support(account);
    change.check(&support).map_err(SyncError::Provider)?;
    refuse_a_taken_name(store, account, &support, change).await?;
    let payload = serde_json::to_value(change)
        .map_err(|e| SyncError::Outbox(format!("encode label change: {e}")))?;
    let idempotency_key =
        IdempotencyKey::new(idempotency).map_err(|e| SyncError::Outbox(e.to_string()))?;
    let resource = ResourceKey::new(LIST_RESOURCE).map_err(|e| SyncError::Outbox(e.to_string()))?;
    let kind = PendingOpKind::MailLabelEdit;
    let op = PendingOp::new(idempotency_key, kind, resource.clone(), payload);
    let op = store.enqueue_pending_op(account.clone(), op).await?;
    let leased = claim_in_turn(store, account, worker, ttl, op, &resource)
        .await?
        .map_err(|reason| unclaimable(op, kind, reason))?;

    let made = run(provider, store, account, &leased, change);
    match holding(store, &leased.lease, ttl, made).await? {
        Ok(applied) => Ok(LabelEditOutcome {
            op: leased.id,
            label: applied.label,
            labels_refreshed: applied.refreshed,
        }),
        Err(err) => Err(SyncError::Provider(err)),
    }
}

/// What a change that went through came to.
pub(super) struct Applied {
    pub(super) label: Option<LabelId>,
    pub(super) refreshed: bool,
}

/// Runs one claimed label change and records its outcome under the lease: the half the inline
/// driver and the drainer share. A success also brings the store up to date.
///
/// The outer `Result` is the store; the inner one is the provider's answer, already recorded
/// against the op either way.
pub(super) async fn run<P, S>(
    provider: &P,
    store: &S,
    account: &AccountId,
    leased: &LeasedPendingOp,
    change: &LabelChange,
) -> Result<Result<Applied, ProviderError>, SyncError>
where
    P: Provider,
    S: Store + StoreRead,
{
    match attempt(provider, store, account, &leased.lease, change).await {
        Ok(LabelReceipt { label, .. }) => {
            // The account has the change: a store that cannot record it is `Unrecorded`, not a
            // store error that says nothing was applied.
            write_applied(store, leased, settled_key(change, label.as_ref())).await?;
            // The change is made and recorded; what cannot be brought up to date now is, at
            // the next sync pass. A pass that read the list before this change and writes it
            // after puts the old list back until that next pass.
            let refreshed = bring_up_to_date(provider, store, account, change, label.as_ref())
                .await
                .is_ok();
            Ok(Ok(Applied { label, refreshed }))
        }
        Err(err) => {
            let recorded = record_failure(store, leased, &err).await;
            // A store failure must not say that a change that may have been made was not.
            if !err.requires_confirmation() {
                recorded?;
            }
            Ok(Err(err))
        }
    }
}

/// Reads the list again, and rewrites a renamed or deleted keyword or category on the stored
/// messages.
async fn bring_up_to_date<P: Provider, S: Store>(
    provider: &P,
    store: &S,
    account: &AccountId,
    change: &LabelChange,
    label: Option<&LabelId>,
) -> Result<(), SyncError> {
    let rewrite = match change {
        LabelChange::Rename { target, .. } if label != Some(target) => {
            LabelRewrite::new(target, label)
        }
        LabelChange::Delete { target } => LabelRewrite::new(target, None),
        _ => None,
    };
    if let Some(rewrite) = rewrite {
        store.rewrite_account_label(account, &rewrite).await?;
    }
    refresh_labels(provider, store, account).await
}

/// Checks the change against what the account holds now, then sends it.
async fn attempt<P: Provider, S: Store>(
    provider: &P,
    store: &S,
    account: &AccountId,
    lease: &OpLease,
    change: &LabelChange,
) -> Result<LabelReceipt, ProviderError> {
    let labels = provider.mail_labels().ok_or_else(unsupported)?;
    change.check(&labels.label_support(account))?;
    let made = labels.change_label(account, change);
    changing(store, lease, provider.connection_info().capabilities, made).await
}

fn unsupported() -> ProviderError {
    ProviderError::invalid_state("this account keeps no labels to change")
}

/// Refuses a create or a rename onto a name that another label of a listed account already
/// has, ignoring case: the stored list, and for categories the ones messages carry that the
/// list lacks. The label being renamed is not another label. An account that keeps no list
/// takes any name.
async fn refuse_a_taken_name<S: Store + StoreRead>(
    store: &S,
    account: &AccountId,
    support: &LabelSupport,
    change: &LabelChange,
) -> Result<(), SyncError> {
    let (LabelChange::Create { name, .. } | LabelChange::Rename { name, .. }) = change else {
        return Ok(());
    };
    if !support.listed {
        return Ok(());
    }
    let own = change.target();
    let mut taken: Vec<String> = store
        .account_labels(account)
        .await?
        .into_iter()
        .filter(|label: &Label| Some(&label.id) != own)
        .map(|label| label.name)
        .collect();
    taken.extend(
        store
            .labels_in_use(account)
            .await?
            .into_iter()
            .filter(|id| Some(id) != own)
            .filter_map(|id| match id {
                LabelId::Category(category) => Some(category.as_str().to_owned()),
                _ => None,
            }),
    );
    let wanted = name.to_lowercase();
    if taken.iter().any(|other| other.to_lowercase() == wanted) {
        return Err(SyncError::Provider(ProviderError::conflict(
            "another label already has this name",
        )));
    }
    Ok(())
}

/// The resource a change serialises on.
#[cfg(test)]
pub(crate) fn resource_of(_change: &LabelChange) -> &'static str {
    LIST_RESOURCE
}

/// The key the outbox records a settled change under: the label it resolved to, else the one it
/// named, else the list.
fn settled_key(change: &LabelChange, label: Option<&LabelId>) -> ProviderKey {
    let text = label
        .or_else(|| change.target())
        .map_or_else(|| LIST_RESOURCE.to_owned(), ToString::to_string);
    ProviderKey::new(text).expect("a label id's text is never empty")
}
