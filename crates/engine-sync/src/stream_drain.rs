//! Committing one [`EmailStream`] into the store, chunk by chunk, under a lease already held.
//!
//! An email pass of an adapter without a feed (`crate::feed_drain`) drains one stream, or two when
//! it widens: the delta, then the band ([`crate::window_cursor`]). Both are applied the same way:
//! each chunk becomes an update by the shared window and patch rules
//! ([`EmailChunk::into_update`](engine_provider::EmailChunk)), its cursor is stamped with the depth
//! the pass records, and the commit is reported. What differs between them is only how the cursor
//! is stamped and whether the commits are a widening's.

use std::{collections::BTreeSet, time::Instant};

use engine_core::{
    ids::{AccountId, MailboxId, ProviderKey},
    mail::Message,
    search_index::project_state_change,
    sync::{SyncScope, SyncState, SyncUpdate, Widening},
    time::UtcDateTime,
};
use engine_provider::{EmailStream, NotGiven};
use engine_store::{
    ApplyBatch, LeaseRequest, Store, StoreError, StoreRead, SyncApplied, SyncLease,
};
use futures_util::StreamExt;

use crate::{
    StreamTuning, SyncCommit, SyncError, SyncObserver, derive_messages, keep_alive::KeepAlive,
    mail_report::SyncTiming, recipients, sent_copies,
};

/// How a drained stream ended.
pub(crate) enum Drained {
    /// It ended cleanly, or on the final chunk of a reconcile, with every chunk committed.
    Ended,
    /// A commit was refused because another pass took the lease.
    Stale,
}

/// One commit of a pass.
pub(crate) struct Commit {
    pub(crate) update: SyncUpdate<Message>,
    /// The cursor to store with it, stamped, or `None` to leave the stored one.
    pub(crate) advance_to: Option<SyncState>,
    /// Whether the pass has now reported all there was.
    pub(crate) ends_pass: bool,
    pub(crate) listed: Listed,
}

impl Commit {
    /// `update`, the cursor left where it is.
    pub(crate) fn held(update: SyncUpdate<Message>, listed: Listed) -> Self {
        Self {
            update,
            advance_to: None,
            ends_pass: false,
            listed,
        }
    }

    /// The cursor alone.
    pub(crate) fn cursor(to: SyncState) -> Self {
        Self {
            advance_to: Some(to),
            ..Self::held(SyncUpdate::delta(Vec::new(), Vec::new()), Listed::default())
        }
    }
}

/// How far a pass has got, as its observer is told.
#[derive(Default)]
pub(crate) struct Progress {
    /// A message a pass sends again (an IMAP backfill's settled attachment flag) is written, but
    /// counted once, so progress never runs past its total.
    counted: BTreeSet<ProviderKey>,
    fetched: usize,
    pub(crate) total: Option<usize>,
}

/// What of one commit's messages the pass had sent before.
#[derive(Default)]
pub(crate) struct Listed {
    repeats: usize,
}

impl Progress {
    /// Counts the messages of the next commit.
    pub(crate) fn list(&mut self, changed: &[Message]) -> Listed {
        let new = changed
            .iter()
            .filter(|message| self.counted.insert(message.id.key().clone()))
            .count();
        self.fetched += new;
        Listed {
            repeats: changed.len() - new,
        }
    }
}

/// Everything one claimed pass commits through, for as long as it holds its lease.
pub(crate) struct Run<'r, S, O> {
    pub(crate) store: &'r S,
    pub(crate) req: &'r LeaseRequest,
    pub(crate) account: &'r AccountId,
    pub(crate) scope: &'r SyncScope,
    /// The depth and batching the pass asks for; every additive chunk is judged by its window.
    pub(crate) tuning: &'r StreamTuning,
    pub(crate) observer: &'r O,
    pub(crate) sent: &'r BTreeSet<MailboxId>,
    pub(crate) lease: &'r SyncLease,
    pub(crate) keep_alive: KeepAlive<'r, S>,
    /// The cursor the store holds for the scope, as this pass last left it.
    pub(crate) left: Option<SyncState>,
    pub(crate) totals: RunningApplied,
    /// The messages the pass went past without having them, each noted once the commit whose
    /// cursor covers it is stored: from then on no pass may name it again, however this one ends.
    pub(crate) not_given: &'r mut Vec<NotGiven>,
}

impl<S, O> Run<'_, S, O>
where
    S: Store + StoreRead,
    O: SyncObserver,
{
    /// Commits `stream` chunk by chunk, stamping each cursor with `stamp`. `widening` is the one
    /// this stream is of, if it is one: it marks the commits for the observer, and dates the mail
    /// it adds without a readable arrival. On an error the lease is still held.
    pub(crate) async fn drain(
        &mut self,
        mut stream: EmailStream<'_>,
        stamp: &(dyn Fn(SyncState) -> SyncState + Sync),
        widening: Option<&Widening>,
        timing: &mut SyncTiming,
    ) -> Result<Drained, SyncError> {
        let mut present: BTreeSet<ProviderKey> = BTreeSet::new();
        let mut progress = Progress::default();
        let mut cut_short = false;
        loop {
            let awaited = Instant::now();
            let next = self.keep_alive.around(stream.next()).await;
            timing.add_fetching(awaited);
            // A clean end: an additive pass has committed and checkpointed its final chunk. Only
            // now does it speak for the mail it did not report, unless changes were left unread; a
            // widening reads older mail alone, and speaks for none.
            let Some(item) = next else {
                return if widening.is_some() || cut_short {
                    Ok(Drained::Ended)
                } else {
                    self.end_pass().await
                };
            };
            let chunk = item?;
            cut_short = chunk.is_cut_short();
            let not_given = chunk.not_given().to_vec();
            let listed = progress.list(&chunk.changed);
            progress.total = chunk.total;
            let is_reconcile_final = chunk.is_reconcile_final();
            // The shared window and patch rules (`EmailChunk::into_update`). On the snapshot path
            // depth is the adapter's, and `prune_account_mail_outside_window` is the backstop.
            let projected = Instant::now();
            let (update, advance_to) = chunk.into_update(&self.tuning.window, &mut present);
            timing.add_deriving(projected);
            let commit = Commit {
                update,
                advance_to: advance_to.map(stamp),
                ends_pass: is_reconcile_final,
                listed,
            };
            let committed = self.commit(commit, &progress, widening, timing).await?;
            if let Drained::Stale = committed {
                return Ok(committed);
            }
            self.not_given.extend(not_given);
            // A reconcile ends on its final (tombstoning) chunk.
            if is_reconcile_final {
                return Ok(committed);
            }
        }
    }

    /// Commits one update and reports it, or answers [`Drained::Stale`] when it was refused.
    pub(crate) async fn commit(
        &mut self,
        commit: Commit,
        progress: &Progress,
        widening: Option<&Widening>,
        timing: &mut SyncTiming,
    ) -> Result<Drained, SyncError> {
        let Commit {
            mut update,
            advance_to,
            ends_pass,
            listed,
        } = commit;
        let projected = Instant::now();
        let mut derived = derive_messages(changed_of(&update));
        if let Some(widening) = widening {
            derived.arrived_by = latest_arrivals(widening, changed_of(&update));
        }
        for change in update.patched() {
            derived.push_state_change(project_state_change(change));
        }
        timing.add_deriving(projected);
        let stored = Instant::now();
        let applied = self
            .apply(&update, &derived, advance_to.as_ref(), ends_pass)
            .await;
        timing.add_storing(stored);
        let mut applied = match applied {
            Ok(applied) => applied,
            Err(SyncError::Store(StoreError::StaleLease)) => return Ok(Drained::Stale),
            Err(other) => return Err(other),
        };
        if advance_to.is_some() {
            self.left = advance_to;
        }
        applied.upserted = applied.upserted.saturating_sub(listed.repeats);
        self.totals.add(applied);
        self.fill_arrivals(changed_of_mut(&mut update)).await;
        self.observer.committed(&SyncCommit {
            scope: self.scope,
            fetched: progress.fetched,
            total: progress.total,
            upserted: changed_of(&update),
            removed: removed_of(&update),
            tombstoned: applied.tombstoned,
            widening: widening.is_some(),
        });
        Ok(Drained::Ended)
    }

    /// Gives each of the just-committed `messages` the server gave no arrival for the one its row
    /// is dated by, so a host that splices the commit places it where a read of the store does.
    ///
    /// The commit is durable by now, so it is reported whatever this read answers: where it fails,
    /// those messages are reported without an arrival.
    async fn fill_arrivals(&self, messages: &mut [Message]) {
        let keys: Vec<ProviderKey> = messages
            .iter()
            .filter(|message| message.received_at.is_none())
            .map(|message| message.id.key().clone())
            .collect();
        if keys.is_empty() {
            return;
        }
        let Ok(arrived) = self.store.mail_arrivals(self.scope, &keys).await else {
            return;
        };
        for message in messages {
            if message.received_at.is_none() {
                message.received_at = arrived.get(message.id.key()).copied();
            }
        }
    }

    /// Says in a commit of its own that the pass has reported all there was, the cursor left where
    /// its last chunk put it.
    pub(crate) async fn end_pass(&self) -> Result<Drained, SyncError> {
        let update = SyncUpdate::delta(Vec::new(), Vec::new());
        match self.apply(&update, &derive_messages(&[]), None, true).await {
            Ok(_) => Ok(Drained::Ended),
            Err(SyncError::Store(StoreError::StaleLease)) => Ok(Drained::Stale),
            Err(other) => Err(other),
        }
    }

    /// Moves the stored cursor to `cursor` alone, in a commit of its own: how a widening records
    /// that its band ended.
    pub(crate) async fn record(&mut self, cursor: SyncState) -> Result<Drained, SyncError> {
        let update = SyncUpdate::delta(Vec::new(), Vec::new());
        let derived = derive_messages(&[]);
        match self.apply(&update, &derived, Some(&cursor), false).await {
            Ok(_) => {
                self.left = Some(cursor);
                Ok(Drained::Ended)
            }
            Err(SyncError::Store(StoreError::StaleLease)) => Ok(Drained::Stale),
            Err(other) => Err(other),
        }
    }

    async fn apply(
        &self,
        update: &SyncUpdate<Message>,
        derived: &engine_store::DerivedWrite,
        advance_to: Option<&SyncState>,
        ends_pass: bool,
    ) -> Result<SyncApplied, SyncError> {
        let (store, account, scope) = (self.store, self.account, self.scope);
        let observations =
            recipients::observations(store, account, scope, update, self.sent).await?;
        let confirmed =
            sent_copies::reconciliations(store, account, scope, update, self.sent).await?;
        let batch = ApplyBatch::with_cursor(update, derived, &confirmed, advance_to)
            .ending_pass(ends_pass)
            .with_recipient_observations(&observations);
        let batch = crate::read_since(batch, self.lease, self.req);
        Ok(store.apply_sync_update(self.lease, batch).await?)
    }
}

/// Accumulates per-chunk apply results into one pass total. Every field sums across
/// chunks: a delta's `removed` tombstones and pending-op reconciliations can land on
/// any chunk, and a reconcile pass tombstones only on its final chunk, so summing is
/// correct in both cases.
#[derive(Default)]
pub(crate) struct RunningApplied {
    upserted: usize,
    tombstoned: usize,
    reconciled: usize,
}

impl RunningApplied {
    fn add(&mut self, applied: SyncApplied) {
        self.upserted += applied.upserted;
        self.tombstoned += applied.tombstoned;
        self.reconciled += applied.reconciled;
    }

    pub(crate) fn into_applied(self) -> SyncApplied {
        SyncApplied {
            upserted: self.upserted,
            tombstoned: self.tombstoned,
            reconciled: self.reconciled,
        }
    }
}

/// The upserted objects of an update (a delta's `changed` or a snapshot's `objects`).
fn changed_of(update: &SyncUpdate<Message>) -> &[Message] {
    match update {
        SyncUpdate::Delta { changed, .. } => changed,
        SyncUpdate::Snapshot { objects, .. } => objects,
    }
}

/// The latest each of `messages` can have arrived, for those the server gave no arrival for:
/// `widening` listed them as older than what the store covered.
fn latest_arrivals(widening: &Widening, messages: &[Message]) -> Vec<(ProviderKey, UtcDateTime)> {
    messages
        .iter()
        .filter(|message| message.received_at.is_none())
        .filter_map(|message| {
            let latest = widening.latest_arrival(message.mailboxes.iter())?;
            Some((message.id.key().clone(), latest))
        })
        .collect()
}

/// [`changed_of`], to be filled in.
fn changed_of_mut(update: &mut SyncUpdate<Message>) -> &mut [Message] {
    match update {
        SyncUpdate::Delta { changed, .. } => changed,
        SyncUpdate::Snapshot { objects, .. } => objects,
    }
}

/// The explicitly-removed keys of an update (empty for a snapshot, whose removals
/// are computed by present-set diff inside the store).
fn removed_of(update: &SyncUpdate<Message>) -> &[ProviderKey] {
    match update {
        SyncUpdate::Delta { removed, .. } => removed,
        SyncUpdate::Snapshot { .. } => &[],
    }
}
