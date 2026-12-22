//! A send nobody could vouch for, resolved by its copy in Sent.
//!
//! An op in `NeedsConfirmation` is a send whose outcome is unknown: the server may have accepted
//! the message, and no answer said so (`ProviderError::needs_confirmation`), or the process ended
//! after handing it over (`interrupted_outcome`). The copy the server filed in Sent is the evidence
//! that it went, and it carries the `Message-ID` the draft was sent under. It is looked for in two
//! places:
//!
//! - **What a sync brings** ([`reconciliations`]): the op resolves in the transaction that stores
//!   the copy (`store-and-sync.md`, "Reconciliation is re-validated in the transaction").
//! - **What the store already holds** ([`settle_by_stored_copies`]): the server can file the copy,
//!   and a push bring it in, while the send is still in flight. No later delta brings an unchanged
//!   copy again, so it is looked up when the send is parked and on every mail pass.
//!
//! Two limits keep that evidence honest. **Only Sent counts**: a draft saved to the server
//! carries the same `Message-ID`, and a copy in Drafts proves nothing was delivered. **Only
//! `NeedsConfirmation` is resolved**: a send still in flight records its own outcome, and
//! resolving it from under its worker would race the receipt.

use std::collections::{BTreeSet, HashMap};

use engine_core::{
    ids::{AccountId, MailboxId, MessageIdHeader, ProviderKey},
    mail::{Message, StoredContent},
    sync::{Keyed, SyncScope, SyncUpdate},
    write::{PendingOpId, PendingOpKind},
};
use engine_provider::Draft;
use engine_store::{
    Confirmation, MailListRow, MailSelector, PendingOpState, PendingReconciliation, Store,
    StoreRead,
};

use crate::{SyncError, changed_objects};

/// The sends awaiting confirmation that `update` shows filed in Sent, planned to resolve to
/// the key of the copy that proves them.
///
/// Reads the outbox only when the update files something in Sent, and a stored payload only
/// for a message a state change moved there (JMAP and Gmail send by moving the draft, so the
/// copy arrives as a change to a key the store already holds).
///
/// # Errors
///
/// Returns [`SyncError`] if a store read fails or a stored payload cannot be decoded.
pub(crate) async fn reconciliations<S>(
    store: &S,
    account: &AccountId,
    scope: &SyncScope,
    update: &SyncUpdate<Message>,
    sent: &BTreeSet<MailboxId>,
) -> Result<Vec<PendingReconciliation>, SyncError>
where
    S: StoreRead + ?Sized,
{
    let mut filed: Vec<(ProviderKey, Vec<MessageIdHeader>)> = changed_objects(update)
        .iter()
        .filter(|message| in_sent(message.mailboxes.iter(), sent))
        .map(|message| {
            (
                message.provider_key().clone(),
                message.envelope.message_id.clone(),
            )
        })
        .collect();
    let moved: Vec<&ProviderKey> = update
        .patched()
        .iter()
        .filter(|change| {
            change
                .state
                .mailboxes
                .as_ref()
                .is_some_and(|mailboxes| in_sent(mailboxes.iter(), sent))
        })
        .map(|change| &change.key)
        .collect();
    if filed.is_empty() && moved.is_empty() {
        return Ok(Vec::new());
    }

    let mut awaiting = awaiting_confirmation(store, account).await?;
    if awaiting.is_empty() {
        return Ok(Vec::new());
    }
    for key in moved {
        let Some(payload) = store.object_payload(scope, key).await? else {
            continue;
        };
        let content: StoredContent =
            serde_json::from_value(payload).map_err(|err| SyncError::Decode(err.to_string()))?;
        filed.push((key.clone(), content.envelope.message_id));
    }

    let mut plans = Vec::new();
    for (key, message_ids) in filed {
        for message_id in message_ids {
            if let Some(op) = awaiting.remove(&message_id) {
                plans.push(PendingReconciliation::new(
                    op,
                    PendingOpState::NeedsConfirmation,
                    key.clone(),
                ));
            }
        }
    }
    Ok(plans)
}

/// How many of the newest messages in Sent are searched for a waiting send's copy.
///
/// The search runs when a send is parked and on every mail pass while one waits, so the copy it
/// looks for was stored since the last of those. This is far more than are sent between two
/// passes, and it keeps the read at the same cost however large Sent is: the read walks the
/// folder's index from the newest message and stops.
const NEWEST_IN_SENT: usize = 500;

/// Settles the account's sends awaiting confirmation whose copy the store already holds in Sent
/// (`sent`), and returns those copies by the op each settled. Reads Sent only while
/// something waits.
///
/// # Errors
///
/// Returns [`SyncError`] if the store fails. The sends then keep waiting, and the next pass looks
/// again.
pub(crate) async fn settle_by_stored_copies<S>(
    store: &S,
    account: &AccountId,
    sent: &BTreeSet<MailboxId>,
) -> Result<HashMap<PendingOpId, MailListRow>, SyncError>
where
    S: Store + StoreRead + ?Sized,
{
    let mut settled = HashMap::new();
    if sent.is_empty() {
        return Ok(settled);
    }
    let mut awaiting = awaiting_confirmation(store, account).await?;
    if awaiting.is_empty() {
        return Ok(settled);
    }
    let folders: Vec<_> = sent
        .iter()
        .map(|mailbox| (account.clone(), mailbox.clone()))
        .collect();
    let copies = store
        .list_mail(
            core::slice::from_ref(account),
            MailSelector::FiledIn(&folders),
            NEWEST_IN_SENT,
        )
        .await?;
    for copy in copies {
        let Some(op) = copy
            .mail
            .message_id
            .as_ref()
            .and_then(|id| awaiting.remove(id))
        else {
            continue;
        };
        let refused = store
            .confirm_pending_op(account.clone(), op, Confirmation::Delivered)
            .await?;
        if refused.is_none() {
            settled.insert(op, copy);
        }
    }
    Ok(settled)
}

/// Whether any of `mailboxes` is a Sent mailbox.
fn in_sent<'a>(
    mut mailboxes: impl Iterator<Item = &'a MailboxId>,
    sent: &BTreeSet<MailboxId>,
) -> bool {
    mailboxes.any(|mailbox| sent.contains(mailbox))
}

/// The account's sends awaiting confirmation, by the `Message-ID` each was sent under.
async fn awaiting_confirmation<S>(
    store: &S,
    account: &AccountId,
) -> Result<HashMap<MessageIdHeader, PendingOpId>, SyncError>
where
    S: StoreRead + ?Sized,
{
    let mut awaiting = HashMap::new();
    for row in store.list_pending_ops(account.clone()).await? {
        if row.kind != Some(PendingOpKind::MailSubmit)
            || row.state != PendingOpState::NeedsConfirmation
        {
            continue;
        }
        // A payload this build cannot read stays listed for the host to answer; it is not
        // evidence of anything here.
        let Ok(draft) = serde_json::from_value::<Draft>(row.payload) else {
            continue;
        };
        awaiting.insert(draft.message_id, row.id);
    }
    Ok(awaiting)
}
