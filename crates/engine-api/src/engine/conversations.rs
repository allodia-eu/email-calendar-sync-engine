//! A folder's list drawn as conversations, what changes it, and the removals that empty rows
//! out of it.

use std::sync::Arc;

use engine_core::ids::{AccountId, MailboxId, ProviderKey};
use engine_store::{
    ConversationChanges, ConversationPage, MailChanged, MailPlace, Store, StoreRead,
};
use engine_sync::{QueuedRemoval, queued_removal};

use crate::{ApiError, Engine};

impl Engine {
    /// Calls `watcher` after every write that changed the stored mail, for as long as the engine
    /// is open: **how a list on screen stays true**. Start watching before reading the first page,
    /// so no change falls between the two.
    ///
    /// It is told of every write whatever made it: a sync, a reply that joins two conversations, a
    /// queued change shown or taken back, a label renamed, a folder forgotten, a prune, an account
    /// removed. The store watches its own rows, so nothing has to report for itself. A change made
    /// through another `Engine` on the same file is not seen.
    ///
    /// - On [`ChangedMessages::Keys`](crate::ChangedMessages::Keys), ask
    ///   [`conversations_of`](Self::conversations_of) about them.
    /// - On [`ChangedMessages::All`](crate::ChangedMessages::All), a write of more messages than
    ///   are named, read the pages shown again.
    ///
    /// It is called once the write has committed and before the call that wrote returns, on the
    /// thread that wrote, so it should hand the change on and return. A message it names may read
    /// as it did. Two writes at once may be told in either order: read what is stored, and do not
    /// count on the order. A watcher that panics is passed over: the write stands, and the other
    /// watchers are told.
    pub fn watch_mail(&self, watcher: impl Fn(&MailChanged) + Send + Sync + 'static) {
        self.store.watch_mail(Arc::new(watcher));
    }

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
    /// `conversations_of` with the keys of the write that moved it.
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
    /// list `mailboxes` make: how a threaded list follows [`watch_mail`](Self::watch_mail) without
    /// being read again.
    ///
    /// Ask with the keys the watcher was told, **and the other members of each conversation shown
    /// that holds one of them**: a message that is stored no more does not say which conversation
    /// it was in, but the rest of it does. Then
    ///
    /// - a conversation of `current` replaces every one shown that shares a member with it (two can
    ///   become one, when a message arrives that joins them), and
    /// - one shown whose members are all in `gone` has left the list.
    ///
    /// One of `current` whose place is below the end of the last page read is left out while more
    /// pages follow ([`conversation_page`](Self::conversation_page)).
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

    /// `account`'s moves, permanent deletes and reports that no sync has shown yet, in the order
    /// they were queued: the messages a host hides from the folder they leave, after a restart as
    /// before it. A message moved and moved back is listed twice; the later one stands.
    ///
    /// One is listed from the moment it is queued. When it leaves:
    ///
    /// - refused by the server for good, or withdrawn: at once, and the message is in its folder;
    /// - accepted, or its answer lost: in the same commit that ends a pass which began after that,
    ///   so the row goes as the removal does. A removal the server never made leaves then too, and
    ///   the message shows again. While another folder holds the message as well, it stays until a
    ///   pass of that one ends.
    ///
    /// **Read this before the page.** A sync between the two reads then hides a row it has already
    /// removed, which does no harm; the other way round, the page still holds the row and nothing
    /// hides it. Entering and leaving this list are told to [`watch_mail`](Self::watch_mail), with
    /// the message's key.
    ///
    /// ⚠️ On Microsoft Graph a removed row can return for one pass: Microsoft documents that a
    /// delta may lack a change the server already accepted, and such a pass still ends as complete.
    ///
    /// ⚠️ In a folder whose passes never end (each fails, or cannot show it read the folder whole),
    /// a removal that was accepted or lost stays listed and its message hidden, also one the server
    /// never made. It is not dropped after a time: nothing has said where the message is.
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
