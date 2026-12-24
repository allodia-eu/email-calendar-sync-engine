//! Mail put in a store the way a pass leaves it, for the suites that read a store back.

use engine_core::{
    ids::MailboxId,
    mail::{Mailbox, Message},
    search_index::project_message,
    sync::{SyncObject, SyncScope, SyncState, SyncUpdate},
};

use super::lease_request;
use crate::{
    apply::{ApplyBatch, DerivedWrite},
    store::Store,
};

/// Commits `messages` to `scope` as one page of a pass. The page ends the pass where it gives a
/// `cursor`; without one the pass is still running.
///
/// # Panics
///
/// When the store refuses, which fails the test that asked.
pub async fn commit_mail<S: Store>(
    store: &S,
    scope: &SyncScope,
    messages: Vec<Message>,
    cursor: Option<&SyncState>,
) {
    let mut derived = DerivedWrite::empty();
    for message in &messages {
        derived.push_mail(project_message(message));
    }
    commit(store, scope, messages, &derived, cursor).await;
}

/// Commits `mailboxes` to `scope`, an account's list of them, as one finished pass.
///
/// # Panics
///
/// When the store refuses, which fails the test that asked.
pub async fn commit_mailboxes<S: Store>(store: &S, scope: &SyncScope, mailboxes: &[&str]) {
    let named = |id: &&str| Mailbox::new(MailboxId::try_from(*id).expect("a mailbox id"), *id);
    let mailboxes = mailboxes.iter().map(named).collect();
    let end = SyncState::new("listed");
    commit(store, scope, mailboxes, &DerivedWrite::empty(), Some(&end)).await;
}

async fn commit<S: Store, T: SyncObject + Send + Sync>(
    store: &S,
    scope: &SyncScope,
    objects: Vec<T>,
    derived: &DerivedWrite,
    cursor: Option<&SyncState>,
) {
    let claim = store
        .claim_sync_scope(scope.account().clone(), scope, lease_request("worker", 300))
        .await
        .expect("the scope is free");
    let update = SyncUpdate::delta(objects, vec![]);
    let unused = SyncState::new("");
    let mut batch = ApplyBatch::new(&update, derived, &[], cursor.unwrap_or(&unused));
    batch.next_state = cursor;
    batch.ends_pass = cursor.is_some();
    store
        .apply_sync_update(&claim.lease, batch)
        .await
        .expect("the page is stored");
    store
        .release_sync_scope(claim.lease)
        .await
        .expect("the lease was held");
}
