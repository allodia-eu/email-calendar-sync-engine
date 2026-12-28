//! A folder's list drawn as conversations, and the queued edits that empty rows out of it.

use engine_core::ids::{AccountId, MailboxId, ProviderKey};
use engine_store::{ConversationChanges, ConversationPage, MailPlace, StoreRead};
use engine_sync::{QueuedRemoval, queued_removal};

use crate::{ApiError, Engine};

impl Engine {
    /// The `limit` conversations that follow `after` in the list `mailboxes` make (one folder, or
    /// a unified inbox), newest first, and whether more follow: **the read a threaded list is
    /// built from**. `after` is the [`place`](crate::MailConversation::place) of the last
    /// conversation of the page before; the first ones when `None`.
    ///
    /// A conversation stands at its newest message filed in `mailboxes`, in the order of
    /// [`mailbox_page`](Self::mailbox_page), and comes with every message of it the store holds.
    /// However long one is, it takes one place on the page. A page costs the messages it passes
    /// and the conversations it meets, not the pages before it.
    ///
    /// A place holds when its message goes. A conversation whose newest message goes moves down,
    /// so a later page can return one an earlier page did: the later answer replaces it. One that
    /// moves up is no longer below `after`; [`conversations_of`](Self::conversations_of) reads it.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Store`] on a backend failure.
    pub async fn conversation_page(
        &self,
        mailboxes: &[(AccountId, MailboxId)],
        after: Option<&MailPlace>,
        limit: usize,
    ) -> Result<ConversationPage, ApiError> {
        Ok(self
            .store
            .list_conversations(mailboxes, after, limit)
            .await?)
    }

    /// What became of the conversations that `keys`, messages of `account`, are in, within the
    /// list `mailboxes` make: how a threaded list follows a [`SyncCommit`](crate::SyncCommit)
    /// without being read again.
    ///
    /// Ask with the keys the commit changed or removed, **and the other members of each
    /// conversation shown that holds one of them**: a message that is stored no more does not say
    /// which conversation it was in, but the rest of it does. Then
    ///
    /// - a conversation of `current` replaces every one shown that shares a member with it (two can
    ///   become one, when a message arrives that joins them), and
    /// - one shown whose members are all in `gone` has left the list.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Store`] on a backend failure.
    pub async fn conversations_of(
        &self,
        mailboxes: &[(AccountId, MailboxId)],
        account: &AccountId,
        keys: &[ProviderKey],
    ) -> Result<ConversationChanges, ApiError> {
        Ok(self
            .store
            .conversations_of(mailboxes, account, keys)
            .await?)
    }

    /// `account`'s queued moves, permanent deletes and reports that have not settled, in the order
    /// they were queued: the messages a host hides from the folder they leave, after a restart as
    /// before it. A message moved and moved back is listed twice; the later one stands.
    ///
    /// One leaves this list when the server has answered, which is before the sync that takes the
    /// message out of the folder.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Store`] on a backend failure.
    pub async fn queued_removals(
        &self,
        account: &AccountId,
    ) -> Result<Vec<QueuedRemoval>, ApiError> {
        let rows = self.store.list_pending_ops(account.clone()).await?;
        Ok(rows.iter().filter_map(queued_removal).collect())
    }
}
