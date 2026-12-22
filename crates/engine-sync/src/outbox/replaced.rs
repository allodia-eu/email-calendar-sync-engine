//! A waiting change that a later one to the same thing has replaced.
//!
//! The store decides this for the changes that name one message or draft
//! (`engine_store::left_to_do`): their resource says what they are about. Folder and label changes
//! share one resource an account, so what they are about is in the request, which only a driver
//! reads. It withdraws the replaced ones as soon as the later change may have reached the server.

use engine_core::{ids::AccountId, write::StateEdit};
use engine_provider::{LabelChange, MailEdit, ProviderError};
use engine_store::{LeasedPendingOp, PendingOpState, Store, StoreRead};
use serde::de::DeserializeOwned;

use super::mailbox_plan::MailboxChange;

/// A request whose later ones on the same thing replace it.
pub(super) trait Replaceable: DeserializeOwned {
    /// Whether this request, made after `older`, leaves nothing of it to do.
    fn replaces(&self, older: &Self) -> bool;
}

impl Replaceable for LabelChange {
    /// A name and a colour are apart. A removal outlasts neither, nor they it: whichever was asked
    /// for last stands.
    fn replaces(&self, older: &Self) -> bool {
        self.target().is_some()
            && self.target() == older.target()
            && !matches!(
                (self, older),
                (Self::Rename { .. }, Self::Recolour { .. })
                    | (Self::Recolour { .. }, Self::Rename { .. })
            )
    }
}

impl Replaceable for MailboxChange {
    fn replaces(&self, older: &Self) -> bool {
        self.target().is_some() && self.target() == older.target()
    }
}

/// Withdraws every waiting change of `account` that `change`, which `leased` just made, replaced.
/// `answer` is what the server said: a change it refused replaces nothing.
///
/// A store that fails here leaves the older change waiting, as it was; the change that was made is
/// recorded either way.
pub(super) async fn withdraw_replaced<S, C, R>(
    store: &S,
    account: &AccountId,
    leased: &LeasedPendingOp,
    change: &C,
    answer: &Result<R, ProviderError>,
) where
    S: Store + StoreRead,
    C: Replaceable,
    R: Sync,
{
    if (answer.as_ref()).is_err_and(|err| !err.requires_confirmation()) {
        return;
    }
    let Ok(rows) = store.list_pending_ops(account.clone()).await else {
        return;
    };
    for row in rows {
        let waits = row.id < leased.id
            && row.state == PendingOpState::Pending
            && row.kind == Some(leased.op.kind);
        if waits && serde_json::from_value(row.payload).is_ok_and(|older| change.replaces(&older)) {
            let _ = store.cancel_pending_op(account.clone(), row.id).await;
        }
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
