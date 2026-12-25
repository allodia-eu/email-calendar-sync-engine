//! The lease-free read surface: [`StoreRead`] and the row shapes it returns.
//!
//! Enough for the contract suite to verify stored state, for early diagnostics, and
//! for a host to render what the store already holds. The writer/lease/outbox half is
//! [`Store`](crate::Store), in `store.rs`.

use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use engine_core::{
    ids::{AccountId, MailboxId, ProviderKey, ThreadId},
    mail::{Category, Keyword, Label, LabelId, LabelMailboxes},
    search_index::MailRow,
    sync::SyncScope,
    time::{ExpansionWindow, Horizon, UtcDateTime},
    version::CollectionTag,
    write::{PendingOpId, PendingOpKind, ResourceKey},
};
use serde_json::Value;

pub use crate::read_counts::{IndexRowCounts, MailboxCounts};
use crate::{
    apply::OccurrenceRow,
    error::Result,
    list_order::{MailFilter, MailListScope, MailOrder},
    outbox::{PendingOpRow, PendingOpState},
    place::MailPlace,
    schema_status::SchemaStatus,
};

/// One row of a mail list read: the stored [`MailRow`], the account it belongs to, and the
/// collections it is filed in.
///
/// The account is carried per row because one read spans several of them — an "all inboxes" view
/// is one query, not a loop with a merge in the caller. The mailboxes are carried because a host
/// decides what is in the *viewed* folder, and a message's placement is a separate axis from its
/// identity (JMAP objects hold several memberships; two IMAP copies are distinct objects with one
/// each).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailListRow {
    /// The account the message belongs to.
    pub account: AccountId,
    /// The mailboxes/labels the message is filed in.
    pub mailboxes: Vec<MailboxId>,
    /// Every keyword on the message — the system ones the row's `flags` also carries as a
    /// bitfield, plus any user keyword or provider label.
    ///
    /// Carried because this read is the message's **whole mutable state**, not only the part a
    /// list paints: the stored payload deliberately holds none of it, so anything rebuilding a
    /// `Message` from storage gets the complete set here rather than from a second read that
    /// could be forgotten.
    pub keywords: Vec<Keyword>,
    /// Every category on the message; empty where the provider keeps none.
    pub categories: Vec<Category>,
    /// The stored row.
    pub mail: MailRow,
}

impl MailListRow {
    /// Projects a normalized message into the list row the store would have written for it.
    ///
    /// A host that watches a sync stream sees whole [`Message`](engine_core::mail::Message)s go by
    /// and has to place them in a list it is already holding. Doing that means projecting them the
    /// way the store does — so it happens here, through the same
    /// [`project_message`](engine_core::search_index::project_message), rather than a second time
    /// in each host with its own idea of what a row's sender or preview is.
    ///
    /// The columns only a store knows are left empty: a derived thread, a computed preview, and
    /// the date of a message that has no `received_at`. A message a sync has committed carries
    /// the last one.
    #[must_use]
    pub fn project(account: &AccountId, message: &engine_core::mail::Message) -> Self {
        Self {
            account: account.clone(),
            mailboxes: message.mailboxes.iter().cloned().collect(),
            keywords: message.keywords.iter().cloned().collect(),
            categories: message.categories.iter().cloned().collect(),
            mail: engine_core::search_index::project_message(message).row,
        }
    }

    /// The message's labels, on whichever axis its provider keeps them ([`LabelId`]).
    /// `label_mailboxes` is its account's, from the account's mailbox list.
    #[must_use]
    pub fn labels(&self, label_mailboxes: &LabelMailboxes) -> Vec<LabelId> {
        label_mailboxes.labels_of(&self.keywords, &self.mailboxes, &self.categories)
    }
}

/// Which mail a [`StoreRead::list_mail`] call selects, within the accounts it is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailSelector<'a> {
    /// Everything, newest first — the windowed list a host renders.
    Newest,
    /// Every message on any of these threads, regardless of date, so a windowed list can expand a
    /// conversation into its full history. An empty slice selects nothing.
    Threads(&'a [ThreadId]),
    /// The messages named by these provider keys. Keys not found (moved, tombstoned) are simply
    /// absent; an empty slice selects nothing.
    Keys(&'a [ProviderKey]),
    /// The messages filed in one mailbox and dated within `[since, until)`. Undated mail has no
    /// place in a span of time and is not selected; an empty span selects nothing.
    Mailbox {
        /// The mailbox the messages are filed in (among any others).
        mailbox: &'a MailboxId,
        /// The inclusive lower bound.
        since: UtcDateTime,
        /// The exclusive upper bound.
        until: UtcDateTime,
    },
    /// The newest messages filed in any of these `(account, mailbox)` pairs, whatever their date —
    /// the windowed list of one folder, or of several (a unified inbox).
    ///
    /// Each mailbox is matched **within its own account only**: a mailbox id is the provider's
    /// own, so the same one on two accounts (`INBOX`) names two folders. A pair whose account is
    /// not among the accounts the read is given selects nothing. A message filed in several of
    /// the named mailboxes, or held in two scopes, is one row. In the order of [`MailPlace`];
    /// undated mail is selected, and last. An empty slice selects nothing. With a place, only the
    /// rows that follow it.
    FiledIn(&'a [(AccountId, MailboxId)], Option<&'a MailPlace>),
}

/// A minimal lease-free read/inspection surface.
///
/// Enough for the contract suite to verify stored state and for early
/// diagnostics; the structured/full-text query path is a separate sub-step.
#[async_trait]
pub trait StoreRead: Send + Sync {
    /// Where this store's schema stands: the version the data is at, the version this build
    /// expects, and what it was upgraded from if opening moved it.
    ///
    /// Lease-free and cheap — a host calls it at startup to log the store's version, and again
    /// when assembling a diagnostic report.
    ///
    /// # Errors
    ///
    /// Returns `StoreError::Backend` on a backend failure.
    async fn schema_status(&self) -> Result<SchemaStatus>;

    /// Every sync scope the store currently knows for `account` (every scope it
    /// has claimed), in ascending [`SyncScope`] order. A per-account search
    /// enumerates these instead of hard-coding which scopes a provider uses, then
    /// routes each by
    /// [`SyncScope::search_domain`](engine_core::sync::SyncScope::search_domain).
    ///
    /// # Errors
    ///
    /// Returns `StoreError::Backend` on a backend failure.
    async fn account_scopes(&self, account: AccountId) -> Result<Vec<SyncScope>>;

    /// The window a scope's occurrence rows are materialized over, or `None` if nothing has
    /// expanded them yet.
    ///
    /// A lease-free read: the sync and reconcile paths resolve the window they must
    /// re-expand a changed event over *before* claiming the scope
    /// ([`crate::Store::set_expansion_window`]).
    ///
    /// # Errors
    ///
    /// Returns `StoreError::Backend` on a backend failure.
    async fn expansion_window(&self, scope: &SyncScope) -> Result<Option<ExpansionWindow>>;

    /// The [`CollectionTag`] recorded with the scope's cursor, or `None` if none was.
    ///
    /// A lease-free read: a pass compares it with the collection listing's tag before claiming
    /// the scope, and skips a collection whose members have not moved
    /// ([`ApplyBatch::collection_tag`](crate::ApplyBatch::collection_tag)).
    ///
    /// # Errors
    ///
    /// Returns `StoreError::Backend` on a backend failure.
    async fn collection_tag(&self, scope: &SyncScope) -> Result<Option<CollectionTag>>;

    /// The date window a windowed event scope's cursor was opened over, or `None` if no pass
    /// has recorded one ([`ApplyBatch::fetch_window`](crate::ApplyBatch::fetch_window)).
    ///
    /// A lease-free read: the engine compares it with the range a host wants before claiming
    /// the scope, so a range already inside it is never fetched again.
    ///
    /// # Errors
    ///
    /// Returns `StoreError::Backend` on a backend failure.
    async fn fetch_window(&self, scope: &SyncScope) -> Result<Option<Horizon>>;

    /// The provider keys of live (non-tombstoned) objects in a scope.
    ///
    /// # Errors
    ///
    /// Returns `StoreError::Backend` on a backend failure.
    async fn object_keys(&self, scope: &SyncScope) -> Result<Vec<ProviderKey>>;

    /// The stored normalized payload for an object, or `None` if absent or
    /// tombstoned.
    ///
    /// # Errors
    ///
    /// Returns `StoreError::Backend` on a backend failure.
    async fn object_payload(&self, scope: &SyncScope, key: &ProviderKey) -> Result<Option<Value>>;

    /// The live objects of a scope named by `keys`, as `(provider key, normalized payload)` pairs
    /// in ascending key order: [`object_payload`](StoreRead::object_payload) for many keys in one
    /// read, so resolving a set of keys costs a query per scope and not one per key and scope.
    ///
    /// A key the scope does not hold (or holds tombstoned) is absent, a key named twice is
    /// returned once, and an empty `keys` or an unknown scope reads back empty.
    ///
    /// # Errors
    ///
    /// Returns `StoreError::Backend` on a backend failure.
    async fn object_payloads(
        &self,
        scope: &SyncScope,
        keys: &[ProviderKey],
    ) -> Result<Vec<(ProviderKey, Value)>>;

    /// The stored date of each message of `scope` named by `keys`: when it arrived
    /// ([`MailRow::date_utc`]). A key the scope holds no dated message for is absent.
    ///
    /// Asked of one scope, because two of an account's scopes can hold one key while a message
    /// moves between their folders, each with a date of its own.
    ///
    /// # Errors
    ///
    /// Returns `StoreError::Backend` on a backend failure.
    async fn mail_arrivals(
        &self,
        scope: &SyncScope,
        keys: &[ProviderKey],
    ) -> Result<BTreeMap<ProviderKey, UtcDateTime>>;

    /// Every live (non-tombstoned) object in a scope as `(provider key, normalized
    /// payload)` pairs, in ascending key order. A batch read for building per-account
    /// views, so a host need not make an N+1 [`object_payload`](StoreRead::object_payload)
    /// call per key.
    ///
    /// # Errors
    ///
    /// Returns `StoreError::Backend` on a backend failure.
    async fn scope_objects(&self, scope: &SyncScope) -> Result<Vec<(ProviderKey, Value)>>;

    /// The mail rows `select` names across `accounts`, newest first and capped at `limit`
    /// (`usize::MAX` for no cap).
    ///
    /// **This is the read a mailbox list is built from, and no other.** It returns the projected
    /// row — sender, subject, date, flags, preview — so a list costs the rows it shows, not the
    /// mail it is drawn from: a backend answers the first page from an ordered index rather than
    /// by ranking every message in the account and then opening the survivors' payloads. Reading
    /// a body or an attachment list still goes to the normalized object, on demand, for the one
    /// message being opened.
    ///
    /// Several accounts in one call is the point, not a convenience: a unified inbox is a
    /// predicate over one table, so the ordering across accounts is the backend's and not a merge
    /// the caller re-derives. An empty `accounts` selects nothing.
    ///
    /// Whether the account holds a message that is **in the message-id graph but carries no
    /// thread** — the one shape the incremental assignment cannot repair by itself.
    ///
    /// A thread is decided when a message is applied, so this is empty in steady state. It is not
    /// empty right after the migration that introduced the graph: that step backfills the graph
    /// rows from the stored payloads but assigns no thread ids, so any message the *old*
    /// whole-account pass had not yet grouped stays ungrouped — and a later arrival cannot adopt
    /// it, because the component lookup reaches a stored message only through the thread id its
    /// row already carries. Its replies would open conversations of their own, quietly, forever.
    ///
    /// Deliberately a question about the damage rather than a flag saying repair is due: a flag
    /// has to be set by whoever knew, and cleared by whoever fixed it, and is wrong if either
    /// forgets. This is true exactly when there is something to fix, so it also catches a rebuild
    /// that failed halfway and a store damaged some way nobody predicted. `engine-sync` asks it
    /// once per mail sync and repairs when the answer is yes — no host is asked to remember
    /// anything.
    ///
    /// # Errors
    ///
    /// Returns `StoreError::Backend` on a backend failure.
    async fn has_ungrouped_graphed_mail(&self, account: &AccountId) -> Result<bool>;

    /// Rows sort newest first by when each message arrived, which is when this store first held it
    /// where the server gave no arrival ([`MailRow::date_utc`]), and the order is **total**: ties
    /// break on the row's own identity, so two reads of an unchanged store return the same sequence
    /// and a host reconciling by row id sees no movement.
    ///
    /// # Errors
    ///
    /// Returns `StoreError::Backend` on a backend failure.
    async fn list_mail(
        &self,
        accounts: &[AccountId],
        select: MailSelector<'_>,
        limit: usize,
    ) -> Result<Vec<MailListRow>>;

    /// The rows of `scope` that meet `filter` (every row when `None`), ranked by `order`
    /// ([`MailOrder::compare`]) and capped at `limit`: a folder's list sorted or narrowed by the
    /// person reading it.
    ///
    /// The whole scope is filtered and ranked before the cap, so the window is the true top of the
    /// order and not a re-ranking of the newest rows. With no filter and
    /// [`MailOrder::newest_first`] it returns what [`list_mail`](Self::list_mail) does, but for a
    /// date tied between two scopes of one account and a message held in both
    /// ([`MailPlace`]). An empty scope returns nothing.
    ///
    /// # Errors
    ///
    /// Returns `StoreError::Backend` on a backend failure.
    async fn list_mail_ordered(
        &self,
        scope: MailListScope<'_>,
        filter: Option<MailFilter<'_>>,
        order: MailOrder,
        limit: usize,
    ) -> Result<Vec<MailListRow>>;

    /// How many rows of `scope` meet `filter` (every row when `None`): the length of the list
    /// [`list_mail_ordered`](Self::list_mail_ordered) reads with no cap, without reading it.
    ///
    /// # Errors
    ///
    /// Returns `StoreError::Backend` on a backend failure.
    async fn count_mail(
        &self,
        scope: MailListScope<'_>,
        filter: Option<MailFilter<'_>>,
    ) -> Result<usize>;

    /// The date of the oldest message `account` holds in `mailbox`: how far back this store
    /// reaches for that mailbox, whatever window synced it. `None` when the mailbox holds no
    /// dated mail.
    ///
    /// # Errors
    ///
    /// Returns `StoreError::Backend` on a backend failure.
    async fn oldest_in_mailbox(
        &self,
        account: &AccountId,
        mailbox: &MailboxId,
    ) -> Result<Option<UtcDateTime>>;

    /// How many messages `account` holds in each mailbox, and how many of them are unread, read
    /// from the index alone: no payload is opened and no message is built.
    ///
    /// A message filed in several mailboxes (JMAP, Gmail labels) counts in each. A mailbox that
    /// holds no message has no entry: absent means `0 / 0`. Counts are of what this device
    /// **holds**, not of what the server does (a window that has not been backfilled is not in
    /// them), and move with every sync and every queued flag change.
    ///
    /// # Errors
    ///
    /// Returns `StoreError::Backend` on a backend failure.
    async fn mailbox_counts(
        &self,
        account: &AccountId,
    ) -> Result<BTreeMap<MailboxId, MailboxCounts>>;

    /// The counts [`mailbox_counts`](Self::mailbox_counts) gives `mailbox` alone, at the cost of
    /// that mailbox's size rather than the account's. A mailbox that holds nothing has zero counts
    /// (not an absent entry), as does an account the store has never seen.
    ///
    /// # Errors
    ///
    /// Returns `StoreError::Backend` on a backend failure.
    async fn mailbox_counts_of(
        &self,
        account: &AccountId,
        mailbox: &MailboxId,
    ) -> Result<MailboxCounts>;

    /// The materialized occurrences in a scope that overlap `window`, ascending by
    /// `(start, end, event)`.
    ///
    /// This is the range read a calendar grid pages over: recurrence lives in the
    /// occurrence rows, not the master event (`store-and-sync.md`), so a host that
    /// reads the events alone sees a weekly meeting once, at the series start. The
    /// window is half-open at **both** ends ([`Horizon::overlaps`]), so an event
    /// ending exactly when a week opens belongs to the previous page only, and a
    /// multi-day event that merely *covers* the window is still returned — it has to
    /// render on every day it spans.
    ///
    /// Order is **specified**, unlike a mail list read's tie-breaking,
    /// because a host lays these rows out geometrically: two hosts given the same window
    /// must place an overlapping event in the same column, and an unstable order would
    /// silently make them disagree. Empty for a non-calendar scope (only events expand)
    /// and for a scope the store has never seen. Occurrences are cleared when their
    /// event is tombstoned, so the rows are exactly the live events' — no liveness
    /// join is needed.
    ///
    /// # Errors
    ///
    /// Returns `StoreError::Backend` on a backend failure.
    async fn scope_occurrences(
        &self,
        scope: &SyncScope,
        window: Horizon,
    ) -> Result<Vec<OccurrenceRow>>;

    /// The current lifecycle state of a pending op, or `None` if unknown.
    ///
    /// # Errors
    ///
    /// Returns `StoreError::Backend` on a backend failure.
    async fn pending_op_state(&self, id: PendingOpId) -> Result<Option<PendingOpState>>;

    /// Every outbox row for `account` that has not settled: what is queued, what is in
    /// flight, what is waiting out a retry, and what is awaiting confirmation.
    ///
    /// This is what makes the outbox a queue rather than a set of ids a caller had to
    /// remember. [`pending_op_state`](Self::pending_op_state) answers about one op the
    /// caller already holds the id of, which a host restarting does not; without an
    /// enumeration it cannot show a user what is still unsent, and cannot offer to
    /// withdraw it.
    ///
    /// Settled rows are excluded: they are kept forever as the idempotency record
    /// (`store-and-sync.md`), so returning them would grow without bound and say nothing
    /// about what is outstanding. Ordered by id, which is enqueue order.
    ///
    /// # Errors
    ///
    /// Returns `StoreError::Backend` on a backend failure.
    async fn list_pending_ops(&self, account: AccountId) -> Result<Vec<PendingOpRow>>;

    /// `account`'s sends awaiting confirmation: the rows of
    /// [`list_pending_ops`](Self::list_pending_ops) of that kind and state.
    ///
    /// Every mail pass asks this, so a backend that can leaves the payloads of the other ops
    /// unread: a draft waiting to be saved or sent carries its attachments.
    ///
    /// # Errors
    ///
    /// Returns `StoreError::Backend` on a backend failure.
    async fn list_unconfirmed_sends(&self, account: AccountId) -> Result<Vec<PendingOpRow>> {
        let mut rows = self.list_pending_ops(account).await?;
        rows.retain(|row| {
            row.kind == Some(PendingOpKind::MailSubmit)
                && row.state == PendingOpState::NeedsConfirmation
        });
        Ok(rows)
    }

    /// `account`'s ops still waiting to run on `resource`: the rows of
    /// [`list_pending_ops`](Self::list_pending_ops) on it that are `Pending`, in id order.
    ///
    /// A drain asks this before each op, so a backend that can reads the payloads of these ops
    /// alone.
    ///
    /// # Errors
    ///
    /// Returns `StoreError::Backend` on a backend failure.
    async fn list_waiting_ops(
        &self,
        account: AccountId,
        resource: &ResourceKey,
    ) -> Result<Vec<PendingOpRow>> {
        let mut rows = self.list_pending_ops(account).await?;
        rows.retain(|row| row.resource_key == *resource && row.state == PendingOpState::Pending);
        Ok(rows)
    }

    /// The counts of derived index rows currently stored for an object, across
    /// every derived kind. Zero for an absent or fully-tombstoned object.
    ///
    /// # Errors
    ///
    /// Returns `StoreError::Backend` on a backend failure.
    async fn index_row_counts(
        &self,
        scope: &SyncScope,
        key: &ProviderKey,
    ) -> Result<IndexRowCounts>;

    /// The labels the account listed at its last refresh
    /// ([`Store::replace_account_labels`](crate::Store::replace_account_labels)), in the order
    /// it listed them. Empty for an account that keeps no list and for one never refreshed.
    ///
    /// # Errors
    ///
    /// Returns `StoreError::Backend` on a backend failure.
    async fn account_labels(&self, account: &AccountId) -> Result<Vec<Label>>;

    /// The labels the account's stored messages carry, whether or not the account lists them:
    /// every distinct keyword that [`LabelId::is_label_keyword`] accepts (never a protocol's own
    /// or a junk verdict) and every distinct category.
    ///
    /// Labels that are mailboxes (Gmail) are **not** read from the messages: a message's
    /// mailbox memberships mix folders and labels, and which mailbox is a label is the
    /// mailbox list's to say, so those come from the registry.
    ///
    /// # Errors
    ///
    /// Returns `StoreError::Backend` on a backend failure.
    async fn labels_in_use(&self, account: &AccountId) -> Result<BTreeSet<LabelId>>;
}
