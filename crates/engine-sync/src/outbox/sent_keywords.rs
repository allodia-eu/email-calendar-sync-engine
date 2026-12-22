//! The keywords of a sent copy, on an adapter that keeps them after the send rather than within it
//! ([`Capabilities::sent_copy_keywords_deferred`](engine_provider::Capabilities::sent_copy_keywords_deferred)).

use std::collections::BTreeSet;

use engine_core::{ids::AccountId, write::PendingOpId};
use engine_provider::{Draft, MailEdit, Provider, SubmissionReceipt};
use engine_store::Store;

/// Queues the edit that puts `draft`'s sent-copy keywords on the copy `send` will leave, and
/// returns its op.
///
/// Queued before the message is handed over and dependent on the send's op, so it runs once the
/// send is known to have been delivered, whoever finds that out: the server's answer, the copy
/// syncing back, or the host after a lost answer or an ended process. A send that is withdrawn
/// takes it along. The drainer applies it, retrying on the store's schedule while the adapter
/// says the copy is not there yet.
///
/// Idempotent by the `Message-ID`, so a send attempted twice queues it once. A failure here is not
/// the send's: it only leaves the keywords off the copy, which sync shows.
pub(super) async fn queue<P, S>(
    provider: &P,
    store: &S,
    account: &AccountId,
    send: PendingOpId,
    draft: &Draft,
) -> Option<PendingOpId>
where
    P: Provider,
    S: Store,
{
    let capabilities = provider.connection_info().capabilities;
    let add = &draft.sent_copy_metadata.keywords;
    if !capabilities.sent_copy_keywords_deferred() || add.is_empty() {
        return None;
    }
    let edit = MailEdit::SetKeywords {
        target: SubmissionReceipt::placeholder_key(&draft.message_id),
        add: add.clone(),
        remove: BTreeSet::new(),
    };
    let idempotency = format!("sent-copy-keywords:{}", draft.message_id.as_str());
    let mut op = super::mail_edit_op(&idempotency, &edit).ok()?;
    op.depends_on.push(send);
    store.enqueue_pending_op(account.clone(), op).await.ok()
}
