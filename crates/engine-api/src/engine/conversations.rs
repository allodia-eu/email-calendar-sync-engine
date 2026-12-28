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
    /// **Page after the last conversation this returned, not after the last row of the list as it
    /// is now.** [`conversations_of`](Self::conversations_of) can return a conversation that stands
    /// far below the last page (an old one was starred, or one shown lost its newest message).
    /// While `more` is true such a one is not added, and one shown is taken away: it arrives with
    /// its page. Paging after it would skip every conversation in between.
    ///
    /// The place holds when its message goes. A conversation that moves down can be on a later page
    /// again: the later answer replaces it. One that moves up is on no later page, and comes from
    /// `conversations_of` with the keys of the commit that moved it.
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
    /// Ask with the commit's [`changed_keys`](crate::SyncCommit::changed_keys), **and the other
    /// members of each conversation shown that holds one of them**: a message that is stored no
    /// more does not say which conversation it was in, but the rest of it does. Then
    ///
    /// - a conversation of `current` replaces every one shown that shares a member with it (two can
    ///   become one, when a message arrives that joins them), and
    /// - one shown whose members are all in `gone` has left the list.
    ///
    /// One of `current` whose place is below the end of the last page read is left out while more
    /// pages follow ([`conversation_page`](Self::conversation_page)).
    ///
    /// A pass that lists a folder whole removes what the server no longer has without naming it:
    /// its commit only counts them ([`tombstoned`](crate::SyncCommit::tombstoned)). When that is
    /// above zero, read the pages shown again.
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
        let rows = self.store.list_mail_edits(account.clone()).await?;
        Ok(rows.iter().filter_map(queued_removal).collect())
    }
}
