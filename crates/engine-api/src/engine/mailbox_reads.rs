//! One mailbox's messages over a span of time, and how far back the store holds that mailbox.

use std::collections::{BTreeMap, HashMap};

use engine_core::{
    ids::{AccountId, MailboxId, ProviderKey},
    mail::Message,
    time::UtcDateTime,
};
use engine_store::{
    MailFilter, MailListRow, MailListScope, MailOrder, MailPlace, MailSelector, MailboxCounts,
    StoreRead,
};

use crate::{ApiError, Engine};

/// What [`Engine::mail_in_mailbox_between`] returns: a span of one mailbox's messages, and how far
/// back the store holds that mailbox.
#[derive(Debug, Clone, PartialEq)]
pub struct MailboxSpan {
    /// The mailbox's messages within the span, newest first.
    pub messages: Vec<Message>,
    /// The date of the oldest message the store holds in the mailbox, whatever span was asked
    /// for: how far back the mailbox reaches on this device. `None` when it holds no mail.
    ///
    /// A span that starts before this is not missing mail the device knows about; reaching
    /// further back needs a deeper sync of the mailbox
    /// ([`MailboxWindows`](crate::MailboxWindows)).
    pub oldest: Option<UtcDateTime>,
}

impl Engine {
    /// The newest `limit` list rows filed in any of `mailboxes`, newest first — **the read a
    /// folder's list, or a unified inbox, is built from**.
    ///
    /// Each `(account, mailbox)` pair names one folder: a mailbox id is the account's own, so the
    /// same id on two accounts is two folders, and each is matched within its account only. A
    /// message filed in several of the named mailboxes (JMAP, Gmail labels) is one row. The rows
    /// are the projected [`MailListRow`] of [`Engine::mail_window`], newest first in the order of
    /// [`MailPlace`] (undated mail last, ties broken on identity), and no payload is opened. The
    /// rows after these are [`mailbox_page`](Self::mailbox_page)'s.
    ///
    /// Use this instead of filtering [`Engine::mail_window`] to a folder: that window is the
    /// newest rows of the whole account, so a quiet folder whose newest mail is older than the
    /// account's newest `limit` rows comes back empty although the store holds it, and a quiet
    /// account's inbox is drowned by a busy account's other folders. This read costs the rows it
    /// returns, not the size of the folder or the account.
    ///
    /// An empty `mailboxes` returns nothing without touching the store.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Store`] on a backend failure.
    pub async fn mailbox_window(
        &self,
        mailboxes: &[(AccountId, MailboxId)],
        limit: usize,
    ) -> Result<Vec<MailListRow>, ApiError> {
        self.mailbox_page(mailboxes, None, limit).await
    }

    /// The `limit` rows of [`mailbox_window`](Self::mailbox_window)'s list that follow `after`,
    /// the [`place`](MailListRow::place) of the last row of the page before; the first ones when
    /// `None`.
    ///
    /// Mail that arrives or goes above the place, its own message included, moves nothing below
    /// it, so no row is repeated or skipped. A page costs the rows it returns, however far down
    /// the list it is. Fewer rows than `limit` is the end of what this device holds, which says
    /// nothing of whether the server holds older mail.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Store`] on a backend failure.
    pub async fn mailbox_page(
        &self,
        mailboxes: &[(AccountId, MailboxId)],
        after: Option<&MailPlace>,
        limit: usize,
    ) -> Result<Vec<MailListRow>, ApiError> {
        if mailboxes.is_empty() {
            return Ok(Vec::new());
        }
        let mut accounts: Vec<AccountId> = Vec::new();
        for (account, _) in mailboxes {
            if !accounts.contains(account) {
                accounts.push(account.clone());
            }
        }
        Ok(self
            .store
            .list_mail(&accounts, MailSelector::FiledIn(mailboxes, after), limit)
            .await?)
    }

    /// The first `limit` messages of `scope` that meet `filter` (all of them when `None`), in
    /// `order`: **a folder's list as the person reading it sorted or narrowed it**, read like
    /// [`mailbox_window`](Self::mailbox_window) (projected rows, no payload opened).
    ///
    /// The whole scope is narrowed and ranked before the cap, so the window is the true top of the
    /// order, never a re-ranking of the newest rows: a folder sorted by sender starts at A however
    /// old that mail is. That costs the size of the folder (of the account for
    /// [`MailListScope::Accounts`]), where the newest-first reads cost the rows they return; with
    /// no filter and [`MailOrder::newest_first`] this **is** the newest-first read
    /// ([`mailbox_window`](Self::mailbox_window), [`mail_window`](Self::mail_window)), at its cost.
    ///
    /// A message with no value for the sort key (no date, sender, subject or reported size) comes
    /// last in either direction; ties fall back to newest first. An empty scope returns nothing.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Store`] on a backend failure.
    pub async fn mail_list_ordered(
        &self,
        scope: MailListScope<'_>,
        filter: Option<MailFilter<'_>>,
        order: MailOrder,
        limit: usize,
    ) -> Result<Vec<MailListRow>, ApiError> {
        if filter.is_none() && order == MailOrder::newest_first() {
            return match scope {
                MailListScope::Accounts(accounts) => self.mail_window(accounts, limit).await,
                MailListScope::FiledIn(pairs) => self.mailbox_window(pairs, limit).await,
            };
        }
        Ok(self
            .store
            .list_mail_ordered(scope, filter, order, limit)
            .await?)
    }

    /// How many messages of `scope` meet `filter` (all of them when `None`): the length
    /// [`mail_list_ordered`](Self::mail_list_ordered) would reach with no cap, counted without
    /// reading the rows. Of the mail this device holds, like
    /// [`mailbox_counts`](Self::mailbox_counts).
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Store`] on a backend failure.
    pub async fn mail_count(
        &self,
        scope: MailListScope<'_>,
        filter: Option<MailFilter<'_>>,
    ) -> Result<usize, ApiError> {
        Ok(self.store.count_mail(scope, filter).await?)
    }

    /// The messages `account` holds in `mailbox` dated within `[since, until)`, newest first and
    /// capped at `limit`, together with the oldest date the store holds for that mailbox.
    ///
    /// A message filed in several mailboxes (JMAP, Gmail) is selected by any of them. Undated
    /// mail has no place in a span of time and is not returned; a span with `since` not before
    /// `until` returns no messages. To page further back, ask again with `until` set to the
    /// oldest date returned.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Store`] on a backend failure.
    pub async fn mail_in_mailbox_between(
        &self,
        account: &AccountId,
        mailbox: &MailboxId,
        since: UtcDateTime,
        until: UtcDateTime,
        limit: usize,
    ) -> Result<MailboxSpan, ApiError> {
        let rows = self
            .store
            .list_mail(
                core::slice::from_ref(account),
                MailSelector::Mailbox {
                    mailbox,
                    since,
                    until,
                },
                limit,
            )
            .await?;
        let order: HashMap<ProviderKey, usize> = rows
            .iter()
            .enumerate()
            .map(|(index, row)| (row.mail.key.clone(), index))
            .collect();
        let keys: Vec<ProviderKey> = rows.into_iter().map(|row| row.mail.key).collect();
        let mut messages = self.messages_by_keys(account, &keys).await?;
        // `messages_by_keys` leaves the order unspecified; the rows came newest first.
        messages.sort_by_key(|message| order.get(message.id.key()).copied());
        let oldest = self.store.oldest_in_mailbox(account, mailbox).await?;
        Ok(MailboxSpan { messages, oldest })
    }

    /// How many messages `account` holds in each mailbox and how many of them are unread, for a
    /// folder list's badges, from counts the store keeps.
    ///
    /// Unread follows [`Message::is_unread`](engine_core::mail::Message::is_unread): neither
    /// `$seen` nor `$draft`, with a flag change still queued in the outbox already applied. A
    /// message filed in several mailboxes (JMAP, Gmail labels) counts in each. A mailbox that
    /// holds no message has **no entry**: absent means no messages, so a host looks its
    /// [`mailboxes`](Self::mailboxes) up here and reads a miss as `0 / 0`.
    ///
    /// The counts are of the mail this device **holds**. They are not the server's totals: a
    /// mailbox synced over a window shows what the window brought in, and moves as a sync or a
    /// deeper window adds mail.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Store`] on a backend failure.
    pub async fn mailbox_counts(
        &self,
        account: &AccountId,
    ) -> Result<BTreeMap<MailboxId, MailboxCounts>, ApiError> {
        Ok(self.store.mailbox_counts(account).await?)
    }

    /// The counts [`mailbox_counts`](Self::mailbox_counts) gives `mailbox`, for that one
    /// mailbox. Both read counts the store keeps with every write, so neither costs more for a
    /// mailbox that holds more; a host that draws every badge asks once with
    /// [`mailbox_counts`](Self::mailbox_counts).
    ///
    /// The numbers mean the same: unread follows
    /// [`Message::is_unread`](engine_core::mail::Message::is_unread), a message filed in several
    /// mailboxes counts in each, and the counts are of the mail this device holds. Unlike the
    /// map, a mailbox that holds nothing (or an account the store has never seen) answers
    /// `0 / 0`, not a miss.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Store`] on a backend failure.
    pub async fn mailbox_counts_of(
        &self,
        account: &AccountId,
        mailbox: &MailboxId,
    ) -> Result<MailboxCounts, ApiError> {
        Ok(self.store.mailbox_counts_of(account, mailbox).await?)
    }

    /// Counts the messages of every stored mailbox again and corrects the counts
    /// [`mailbox_counts`](Self::mailbox_counts) reads where they differ, returning how many
    /// mailboxes did.
    ///
    /// **Nothing is required to call this.** The store keeps the counts with every write, so the
    /// answer is zero, and a host that gets another number logs it: that is a fault of the engine.
    /// It is here for counts someone has reason to doubt. It reads every message row of the store
    /// and holds other writes up meanwhile, so it is not for a hot path.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Store`] on a backend failure.
    pub async fn recount_mailboxes(&self) -> Result<usize, ApiError> {
        Ok(self.store.recount_mailboxes().await?)
    }
}
