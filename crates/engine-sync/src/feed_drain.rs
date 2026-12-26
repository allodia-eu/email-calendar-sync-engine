//! Committing one pass of a [`MailFeed`] into the store as it arrives, under a lease already held.
//!
//! The counterpart of [`Run::drain`] for an adapter that offers a feed
//! ([`Provider::mail_feed`](engine_provider::Provider::mail_feed)). Each step is committed by the
//! same helpers; what differs is who says that the pass is whole. A stream says so by ending. A
//! feed names its outcome, and only a proven end ([`PagedStep::Finished`]) removes what a snapshot
//! did not list, or lets the store settle the changes whose answer was lost. After any other
//! ending the store keeps what it holds, and the next pass goes on from where this one got to.

use std::{collections::BTreeSet, time::Instant};

use engine_core::{
    ids::ProviderKey,
    mail::MailStateChange,
    sync::{MailboxWindows, SyncState, SyncUpdate, Widening},
};
use engine_provider::{
    Checkpoint, Coverage, EmailChunk, FeedChanges, FeedScope, FeedTuning, MailFeed, PagedPass,
    PagedStep, PassFailure, PassMode, ProviderError, RAW_STATE_FEED, Stopped, SyncKind,
};
use engine_store::{Store, StoreRead};

use crate::{
    SyncError, SyncObserver,
    mail_report::SyncTiming,
    stream_drain::{Commit, Drained, Listed, Progress, Run},
};

/// Where a pass over a feed starts and how deep it reaches.
pub(crate) struct Asked {
    /// The provider's own cursor, without the depth stored beside it; a snapshot when `None`.
    pub(crate) from: Option<SyncState>,
    /// The depth a snapshot lists.
    pub(crate) depth: MailboxWindows,
}

impl<S, O> Run<'_, S, O>
where
    S: Store + StoreRead,
    O: SyncObserver,
{
    /// Commits one pass of `feed`, stamping each cursor with `stamp`. `widening` is the one whose
    /// interrupted reopen this pass continues, if it does. On an error the lease is still held.
    ///
    /// A message whose answer could not be read fails the pass: a cursor stored past it would lose
    /// it for good. One the server withheld is passed over, or it would stop its scope on every
    /// pass. It stays present, is noted in [`Run::withheld`], and leaves the pass settling nothing.
    pub(crate) async fn drain_feed(
        &mut self,
        feed: &dyn MailFeed,
        asked: Asked,
        stamp: &(dyn Fn(SyncState) -> SyncState + Sync),
        widening: Option<&Widening>,
        timing: &mut SyncTiming,
    ) -> Result<Drained, SyncError> {
        let scope = FeedScope::new(self.scope.clone(), RAW_STATE_FEED);
        let from = asked
            .from
            .map(|state| Checkpoint::new(scope.clone(), state));
        let tuning = FeedTuning {
            fetch_batch: self.tuning.fetch_batch,
            chunk_size: self.tuning.chunk_size,
        };
        let mut pass = PagedPass::start(feed, &scope, from.as_ref(), asked.depth, tuning);
        let mut present: BTreeSet<ProviderKey> = BTreeSet::new();
        let mut progress = Progress::default();
        let stored = |at: &Checkpoint| stamp(at.state().clone());
        loop {
            let awaited = Instant::now();
            let step = self.keep_alive.around(pass.next()).await;
            timing.add_fetching(awaited);
            let commits = match step.map_err(failed)? {
                PagedStep::Changes(kind, mut changes) => {
                    if !changes.unreadable.is_empty() {
                        return Err(unreadable(changes.unreadable.len()).into());
                    }
                    progress.total = changes.total.or(progress.total);
                    let withheld = core::mem::take(&mut changes.withheld);
                    present.extend(withheld.iter().cloned());
                    self.withheld.extend(withheld);
                    // An item may hold no more than the total, which the next commit reports.
                    if changes.is_empty() {
                        continue;
                    }
                    self.commits_of(kind, changes, &mut present, &mut progress)
                }
                PagedStep::Checkpoint(at) => vec![Commit::cursor(stored(&at))],
                PagedStep::Finished(proof) => {
                    let to = stored(proof.to());
                    if let Coverage::Everything { .. } = proof.coverage() {
                        let commit = Commit {
                            update: SyncUpdate::snapshot(Vec::new(), core::mem::take(&mut present)),
                            ends_pass: self.withheld.is_empty(),
                            ..Commit::cursor(to)
                        };
                        return self.commit(commit, &progress, widening, timing).await;
                    }
                    if let Drained::Stale = self.reach(to, &progress, widening, timing).await? {
                        return Ok(Drained::Stale);
                    }
                    // A widening's reopen reads older mail alone, and speaks for no other.
                    if widening.is_some() || !self.withheld.is_empty() {
                        return Ok(Drained::Ended);
                    }
                    return self.end_pass().await;
                }
                PagedStep::Unfinished(part) => {
                    let to = stored(part.resume());
                    let reached = self.reach(to, &progress, widening, timing).await?;
                    if part.why() == Stopped::Interrupted {
                        return Err(failed(PassFailure::Interrupted { last: None }).into());
                    }
                    return Ok(reached);
                }
            };
            for commit in commits {
                if let Drained::Stale = self.commit(commit, &progress, widening, timing).await? {
                    return Ok(Drained::Stale);
                }
            }
        }
    }

    /// Stores `to` as where the pass got, unless its last checkpoint was that already.
    async fn reach(
        &mut self,
        to: SyncState,
        progress: &Progress,
        widening: Option<&Widening>,
        timing: &mut SyncTiming,
    ) -> Result<Drained, SyncError> {
        if self.left.as_ref() == Some(&to) {
            return Ok(Drained::Ended);
        }
        self.commit(Commit::cursor(to), progress, widening, timing)
            .await
    }

    /// The commits one item of changes takes. None moves the cursor: a checkpoint does, once
    /// everything before it is stored.
    ///
    /// The window and present rules are the stream's ([`EmailChunk::into_update`]). An update
    /// drops a state change to a message it also holds whole, and a feed's is the later word on
    /// such a message, so it goes in a commit behind it.
    fn commits_of(
        &self,
        kind: SyncKind,
        changes: FeedChanges,
        present: &mut BTreeSet<ProviderKey>,
        progress: &mut Progress,
    ) -> Vec<Commit> {
        let listed = progress.list(&changes.changed);
        let whole: BTreeSet<&ProviderKey> = changes.changed.iter().map(|m| m.id.key()).collect();
        let (later, patched): (Vec<MailStateChange>, Vec<_>) = changes
            .patched
            .into_iter()
            .partition(|change| whole.contains(&change.key));
        let mut chunk = EmailChunk::additive_held(changes.changed, changes.removed, None);
        if kind == SyncKind::Snapshot {
            chunk.mode = PassMode::Reconcile;
        }
        chunk.patched = patched;
        chunk.present = changes.present;
        let (update, _) = chunk.into_update(&self.tuning.window, present);
        let mut commits = vec![Commit::held(update, listed)];
        if !later.is_empty() {
            let update = SyncUpdate::delta(Vec::new(), Vec::new()).with_patched(later);
            commits.push(Commit::held(update, Listed::default()));
        }
        commits
    }
}

/// A pass's failure as the sync's own.
fn failed(failure: PassFailure) -> ProviderError {
    match failure {
        PassFailure::Failed(error) => error,
        PassFailure::InvalidCursor => {
            ProviderError::invalid_state("the mail feed does not offer the scope that is synced")
        }
        PassFailure::Interrupted { .. } => {
            ProviderError::retryable("the mail feed stopped before it said how the pass ended")
        }
    }
}

fn unreadable(count: usize) -> ProviderError {
    ProviderError::permanent(format!(
        "{count} of the messages the server sent cannot be read"
    ))
}
