//! Folder-tree changes through the outbox: durable op, a check against the server's folder
//! list, the provider call, the outcome.
//!
//! The payload is the [`MailboxChange`] the host asked for, never the
//! [`MailboxEdit`](engine_provider::MailboxEdit) it came to: which name a trashed folder takes, and
//! whether the folder is still where the user saw it, are decided when the op **runs**, against the
//! list as the server has it then ([`mailbox_plan`](super::mailbox_plan)). A change that waited out
//! an afternoon offline is judged against the afternoon's end, not its start.
//!
//! Every change to one account's tree serialises on one resource. On IMAP a folder's key is
//! its path, so renaming a folder moves the key of every folder inside it; two changes to
//! one tree running at once could each name a folder the other has just moved.

use core::time::Duration;

use engine_core::{
    ids::{AccountId, MailboxId, ProviderKey},
    mail::Mailbox,
    sync::SyncUpdate,
    write::{IdempotencyKey, PendingOp, PendingOpId, PendingOpKind, ResourceKey},
};
use engine_provider::{Provider, ProviderError};
use engine_store::{LeasedPendingOp, OpLease, Store, StoreRead, WorkerId};

use super::{
    changing,
    drain_report::WithdrawnOp,
    holding,
    mailbox_plan::{MailboxChange, Plan, plan},
    record_failure,
    turns::{claim_in_turn, folder_changes_replaced, withdraw_replaced},
    unclaimable, write_applied,
};
use crate::SyncError;

/// The resource every change to one account's folder tree serialises on.
const TREE_RESOURCE: &str = "mailbox-tree";

/// The result of a folder change that went through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailboxEditOutcome {
    /// The durable op that recorded the change.
    pub op: PendingOpId,
    /// The folder the change resolved to: the new folder, or the changed folder's key
    /// **after** the change, which on IMAP is not the key it had. `None` when no folder
    /// remains.
    pub mailbox: Option<MailboxId>,
}

/// Changes the account's folder tree through the outbox: durable op → claim → check the
/// server's folder list → provider `edit_mailbox` → record.
///
/// `idempotency` must be unique per change the user made, for the reason it must be on a
/// mail edit: two renames of one folder are two ops.
///
/// It takes the place of a waiting change to the same folder, seen in the same place: what that one
/// changed and this one leaves as it was seen is changed as well, so a move built from a folder
/// whose rename waits keeps the new name. The older change is withdrawn once this one was made, and
/// is still made where this one is refused. A change that gives back the name and the place the
/// folder was seen with takes the waiting ones back. A removal that waits is withdrawn at once.
///
/// A failure is recorded against the op and returned. A retryable one (no network) parks
/// the op for [`drain_outbox`](super::drain_outbox), which runs the same check before it
/// sends, so a change queued offline is still refused if the folder changed elsewhere in
/// the meantime.
///
/// # Errors
///
/// Returns [`SyncError::Provider`] if the change is refused or fails (after recording it),
/// with a name outside the portable policy
/// ([`validate_mailbox_name`](engine_core::mail::validate_mailbox_name)) refused before
/// anything is queued, its typed [`MailboxNameError`](engine_core::mail::MailboxNameError) as
/// the error's source;
/// [`SyncError::Queued`] if it waits behind an earlier change to the tree, for the next drain;
/// [`SyncError::Store`] on a store failure; or [`SyncError::Outbox`] if the change cannot
/// be encoded or the just-enqueued op is not claimable.
pub async fn edit_mailbox<P, S>(
    provider: &P,
    store: &S,
    account: &AccountId,
    worker: WorkerId,
    ttl: Duration,
    idempotency: &str,
    change: &MailboxChange,
) -> Result<MailboxEditOutcome, SyncError>
where
    P: Provider,
    S: Store + StoreRead,
{
    change
        .validate()
        .map_err(|err| SyncError::Provider(err.into()))?;
    let payload = serde_json::to_value(change)
        .map_err(|e| SyncError::Outbox(format!("encode folder change: {e}")))?;
    let idempotency_key =
        IdempotencyKey::new(idempotency).map_err(|e| SyncError::Outbox(e.to_string()))?;
    let resource = ResourceKey::new(TREE_RESOURCE).map_err(|e| SyncError::Outbox(e.to_string()))?;
    let kind = PendingOpKind::MailboxEdit;
    let op = PendingOp::new(idempotency_key, kind, resource.clone(), payload);
    let op = store.enqueue_pending_op(account.clone(), op).await?;
    let leased = claim_in_turn(store, account, worker, ttl, op, &resource)
        .await?
        .map_err(|reason| unclaimable(op, kind, reason))?;

    let made = run(provider, store, account, &leased, change);
    match holding(store, &leased.lease, ttl, made).await?.mailbox {
        Ok(mailbox) => Ok(MailboxEditOutcome {
            op: leased.id,
            mailbox,
        }),
        Err(err) => Err(SyncError::Provider(err)),
    }
}

/// What running a folder change came to.
pub(super) struct Made {
    /// The provider's answer, already recorded against the op.
    pub(super) mailbox: Result<Option<MailboxId>, ProviderError>,
    /// The waiting changes it took the place of.
    pub(super) withdrawn: Vec<WithdrawnOp>,
}

/// Runs one claimed folder change and records its outcome under the lease: the half the
/// inline driver and the drainer share.
///
/// It is made with what the waiting changes it takes the place of asked for besides
/// ([`MailboxChange::over`]). Those are withdrawn once it was made, or may have been: one that is
/// refused leaves them to be made.
pub(super) async fn run<P, S>(
    provider: &P,
    store: &S,
    account: &AccountId,
    leased: &LeasedPendingOp,
    change: &MailboxChange,
) -> Result<Made, SyncError>
where
    P: Provider,
    S: Store + StoreRead,
{
    let replaced = folder_changes_replaced(store, account, leased, change).await?;
    let change = change.over(replaced.iter().map(|(_, older)| older));
    let answer = attempt(provider, store, account, &leased.lease, &change).await;
    let withdrawn = match &answer {
        Err(err) if !err.requires_confirmation() => Vec::new(),
        _ => withdraw_replaced(store, account, replaced, leased.id).await,
    };
    match &answer {
        Ok(mailbox) => {
            write_applied(store, leased, settled_key(&change, mailbox.as_ref())).await?;
        }
        Err(err) => {
            let recorded = record_failure(store, leased, err).await;
            // A store failure must not say that a change that may have been made was not.
            if !err.requires_confirmation() {
                recorded?;
            }
        }
    }
    Ok(Made {
        mailbox: answer,
        withdrawn,
    })
}

/// Reads the folder list, decides what the change still means, and sends it if anything is
/// left to send.
async fn attempt<P: Provider, S: Store>(
    provider: &P,
    store: &S,
    account: &AccountId,
    lease: &OpLease,
    change: &MailboxChange,
) -> Result<Option<MailboxId>, ProviderError> {
    let current = current_folders(provider, account).await?;
    match plan(change, &current)? {
        Plan::Done(mailbox) => Ok(mailbox),
        Plan::Send(edit) => {
            let made = provider.edit_mailbox(account, &edit);
            let receipt =
                changing(store, lease, provider.connection_info().capabilities, made).await?;
            Ok(receipt.mailbox)
        }
    }
}

/// The account's folders as the server has them now: a full read, never the delta the
/// sync cursor would give.
async fn current_folders<P: Provider>(
    provider: &P,
    account: &AccountId,
) -> Result<Vec<Mailbox>, ProviderError> {
    Ok(match provider.sync_mailboxes(account, None).await?.update {
        SyncUpdate::Snapshot { objects, .. } => objects,
        SyncUpdate::Delta { changed, .. } => changed,
    })
}

/// The key the outbox records a settled change under: the folder it resolved to, else the
/// one it named.
fn settled_key(change: &MailboxChange, mailbox: Option<&MailboxId>) -> ProviderKey {
    let named = match change {
        MailboxChange::Create { parent, .. } => parent.as_ref(),
        MailboxChange::Update { target, .. }
        | MailboxChange::Trash { target, .. }
        | MailboxChange::Delete { target } => Some(target),
    };
    mailbox.or(named).map_or_else(
        || ProviderKey::new(TREE_RESOURCE).expect("a non-empty literal is a valid key"),
        |id| id.key().clone(),
    )
}
