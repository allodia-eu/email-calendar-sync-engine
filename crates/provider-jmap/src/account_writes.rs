//! Changes to messages under the state of the read that justified them, with evidence of what
//! became of each.
//!
//! The guard is `ifInState` (RFC 8620 §5.3) with the account's `Email` state, which is what the
//! feed's checkpoints hold. Every change of any message moves that state, so a batch hands each
//! edit the state the one before it left (`newState`). It refuses a write decided on a stale read
//! and does not keep two overlapping writers apart (STALWART-18 in `spec-deviations.md`).

use async_trait::async_trait;
use engine_core::error::FailureClass;
use engine_provider::{
    BatchEvidence, Checkpoint, MailEdit, MailEditReceipt, MailWrites, NotApplied, ProviderError,
    WriteEvidence,
};

use crate::{JmapAccount, email_band::split, error::JmapError, mutate::edit_mail_guarded};

#[async_trait]
impl MailWrites for JmapAccount {
    async fn edit(
        &self,
        edits: &[MailEdit],
        unless_changed_since: Option<&Checkpoint>,
    ) -> WriteEvidence<MailEditReceipt> {
        if unless_changed_since.is_some_and(|guard| *guard.scope() != self.scope()) {
            let error = ProviderError::permanent("the guard is not this account's mail state");
            return WriteEvidence::Unapplied(NotApplied::Local, error);
        }
        let account = match self.provider.mail_account() {
            Ok(account) => account,
            Err(error) => return WriteEvidence::Unapplied(NotApplied::Unsupported, error.into()),
        };
        let mut guard = unless_changed_since.map(|guard| split(guard.state()).0);
        let mut batch = BatchEvidence::new();
        for edit in edits {
            if !batch.sends(edit.target()) {
                continue;
            }
            let executor = self.provider.executor.as_ref();
            let evidence = match edit_mail_guarded(executor, &account, edit, guard.as_ref()).await {
                Ok((receipt, new_state)) => {
                    // An edit that names no new state leaves the old guard, which refuses the
                    // next one rather than sending it unguarded.
                    if guard.is_some() {
                        guard = new_state.or(guard);
                    }
                    WriteEvidence::Applied(receipt)
                }
                Err(error) => evidence(error),
            };
            batch.settle(edit.target(), evidence);
        }
        batch.finish()
    }
}

/// What a failed [`edit_mail_guarded`] says of its message.
///
/// [`NotApplied::Stale`] is every [`Conflict`](FailureClass::Conflict) but one. A message to
/// delete that is not in Trash was refused for where it is, which the delete read for itself, and
/// not for a read of the caller's gone stale: under a guard it was outside Trash in the guard's
/// state too, and without one the caller named no state. Another read finds it in the same place.
///
/// The write itself reports an unknown outcome as [`JmapError::Unconfirmed`], so any other error
/// that could leave one unknown came from the read a delete makes first.
fn evidence(error: JmapError) -> WriteEvidence<MailEditReceipt> {
    let why = match &error {
        JmapError::Unconfirmed(_) => return WriteEvidence::Unknown(error.into()),
        JmapError::Refused(_) => NotApplied::Unsupported,
        JmapError::NotInTrash(_) => NotApplied::Refused,
        JmapError::Transport(_) | JmapError::Credential(_) => NotApplied::NeverSent,
        read if read.may_have_been_applied() => NotApplied::NeverSent,
        answered => match answered.failure_class() {
            FailureClass::RateLimited => NotApplied::Throttled,
            FailureClass::Conflict => NotApplied::Stale,
            _ => NotApplied::Refused,
        },
    };
    WriteEvidence::Unapplied(why, error.into())
}

#[cfg(test)]
#[path = "account_writes_tests.rs"]
mod tests;
