//! A pass collected for a host that **decides** from it, for example that a write of its own did
//! not land.
//!
//! Absence proves something only when a pass reached its end, so an incomplete one is another type.

use engine_core::{
    ids::{MailboxId, ProviderKey},
    mail::{MailStateChange, Message},
    sync::MailboxWindows,
};

use crate::{
    Checkpoint, FeedChanges, FeedGuarantee, FeedItem, FeedPass, FeedScope, FeedTuning, MailFeed,
    PassFailure, PassOutcome, ProviderError,
};

/// What a finished pass covered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Coverage {
    /// Every change from this baseline to [`Finished::to`].
    Since(Checkpoint),
    /// Everything the scope holds within `window`, named by [`FeedChanges::present`]. A message
    /// named there and in neither `changed` nor `patched` is as the baseline's reader has it.
    Everything {
        /// The coverage of the content.
        window: MailboxWindows,
        /// Whether it replaced a delta from the baseline asked for.
        fell_back: bool,
    },
}

/// A pass that reached its end.
///
/// It holds every change the server had accepted before [`Collected::read`] was called: an
/// adapter whose server ends a paged walk earlier walks on until it does. So a host deciding
/// about a write of its own asks for the pass after that write returned, and keeps no `Finished`
/// across a write. No read covers a write that got no answer and may still be running.
///
/// Only a `Finished` may be decided from, and only [`Collected::read`] makes one, from a feed it
/// asks itself. An incomplete pass is an [`Unfinished`]: what it saw, and where to resume. The two
/// share no type, so no match arm, wildcard or not, can hand an incomplete pass to a function that
/// takes a `Finished`:
///
/// ```
/// use engine_provider::{Collected, Finished};
/// fn decide(_: &Finished) {}
/// fn host(pass: Collected) {
///     if let Collected::Finished(finished) = pass {
///         decide(&finished);
///     }
/// }
/// ```
///
/// An unfinished pass cannot be decided from:
///
/// ```compile_fail,E0308
/// use engine_provider::{Collected, Finished};
/// fn decide(_: &Finished) {}
/// fn host(pass: Collected) {
///     if let Collected::Unfinished(unfinished) = pass {
///         decide(&unfinished);
///     }
/// }
/// ```
///
/// What it saw is not a set of changes:
///
/// ```compile_fail,E0599
/// fn host(unfinished: engine_provider::Unfinished) {
///     let _ = unfinished.changes();
/// }
/// ```
///
/// Nor is one item of a pass:
///
/// ```compile_fail,E0308
/// use engine_provider::{FeedItem, Finished};
/// fn decide(_: &Finished) {}
/// fn host(item: FeedItem) {
///     decide(&item);
/// }
/// ```
///
/// A wildcard arm holds a [`Collected`], which is not one either:
///
/// ```compile_fail,E0308
/// use engine_provider::{Collected, Finished};
/// fn decide(_: &Finished) {}
/// fn host(pass: Collected) {
///     match pass {
///         Collected::Finished(finished) => decide(&finished),
///         other => decide(&other),
///     }
/// }
/// ```
///
/// No host can write one out:
///
/// ```compile_fail,E0451
/// use engine_provider::{Finished, Unfinished};
/// fn host(unfinished: Unfinished) -> Finished {
///     Finished {
///         coverage: todo!(),
///         to: unfinished.resume().clone(),
///         changes: todo!(),
///     }
/// }
/// ```
///
/// Nor turn a stream of its own into one, short of implementing [`MailFeed`], which is an
/// adapter's promise to keep:
///
/// ```compile_fail,E0624
/// # async fn host(pass: engine_provider::FeedPass<'_>) {
/// let _ = engine_provider::Collected::collect(pass, true).await;
/// # }
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct Finished {
    coverage: Coverage,
    to: Checkpoint,
    changes: FeedChanges,
}

impl Finished {
    /// What it covered.
    #[must_use]
    pub fn coverage(&self) -> &Coverage {
        &self.coverage
    }

    /// The checkpoint to continue with.
    #[must_use]
    pub fn to(&self) -> &Checkpoint {
        &self.to
    }

    /// The changes, all of them.
    #[must_use]
    pub fn changes(&self) -> &FeedChanges {
        &self.changes
    }

    /// Whether this pass over `feed` lists `folder`'s mail. A host asks before it concludes that
    /// something is not in the folder: a pass over another folder's scope says nothing about it.
    #[must_use]
    pub fn covers(&self, feed: &dyn MailFeed, folder: &MailboxId) -> bool {
        feed.scope_for(folder).as_ref() == Some(self.to.scope())
    }
}

/// What an unfinished pass delivered. The checkpoint to resume from lies behind all of it, so it
/// is recorded before resuming. Each entry was true of the server when it was read; nothing
/// follows from an entry's absence.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Seen(FeedChanges);

impl Seen {
    /// Messages seen created or replaced.
    #[must_use]
    pub fn messages(&self) -> &[Message] {
        &self.0.changed
    }

    /// Changes of keywords, labels or filing seen, each with the whole resulting state.
    #[must_use]
    pub fn state_changes(&self) -> &[MailStateChange] {
        &self.0.patched
    }

    /// Keys seen destroyed.
    #[must_use]
    pub fn destroyed(&self) -> &[ProviderKey] {
        &self.0.removed
    }
}

/// Why a pass did not finish.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stopped {
    /// The delta stopped before the server's changes did.
    CutShort,
    /// The feed cannot prove where its deltas end.
    Unproven,
    /// The stream ended without an outcome, after a checkpoint.
    Interrupted,
}

/// A pass that did not reach its end.
#[derive(Debug, Clone, PartialEq)]
pub struct Unfinished {
    seen: Seen,
    resume: Checkpoint,
    why: Stopped,
}

impl Unfinished {
    /// What arrived.
    #[must_use]
    pub fn seen(&self) -> &Seen {
        &self.seen
    }

    /// Where to resume.
    #[must_use]
    pub fn resume(&self) -> &Checkpoint {
        &self.resume
    }

    /// Why it stopped.
    #[must_use]
    pub fn why(&self) -> Stopped {
        self.why
    }
}

/// A whole pass, collected.
#[derive(Debug, Clone, PartialEq)]
#[must_use]
pub enum Collected {
    /// It reached its end: decide from it.
    Finished(Finished),
    /// It did not: record what it saw and resume.
    Unfinished(Unfinished),
}

impl Collected {
    /// Asks `feed` for a pass over `scope` from `from` and drains it.
    ///
    /// # Errors
    ///
    /// The pass's failure; [`PassFailure::Interrupted`] only when no checkpoint arrived; a
    /// permanent failure when the feed answers for another scope or baseline than asked.
    pub async fn read(
        feed: &dyn MailFeed,
        scope: &FeedScope,
        from: Option<&Checkpoint>,
        window: MailboxWindows,
        tuning: FeedTuning,
    ) -> Result<Self, PassFailure> {
        let proves = feed.guarantee() == FeedGuarantee::EndsExplicitly;
        let collected = Self::collect(feed.pass(scope, from, window, tuning), proves).await?;
        let (at, as_asked) = match &collected {
            Self::Finished(done) => match &done.coverage {
                Coverage::Since(since) => (&done.to, Some(since) == from),
                Coverage::Everything { .. } => (&done.to, true),
            },
            Self::Unfinished(part) => (&part.resume, true),
        };
        if as_asked && at.scope() == scope {
            Ok(collected)
        } else {
            Err(PassFailure::Failed(ProviderError::permanent(
                "the feed answered for another scope or baseline than asked",
            )))
        }
    }

    async fn collect(mut pass: FeedPass<'_>, proves: bool) -> Result<Self, PassFailure> {
        let mut changes = FeedChanges::default();
        let (resume, why) = loop {
            let outcome = match pass.next().await {
                Ok(FeedItem::Changes(_, more)) => {
                    changes.absorb(more);
                    continue;
                }
                Ok(FeedItem::Checkpoint(_)) => continue,
                Ok(FeedItem::End(outcome)) => outcome,
                Err(PassFailure::Interrupted { last: Some(at) }) => {
                    break (at, Stopped::Interrupted);
                }
                Err(failure) => return Err(failure),
            };
            let (coverage, to) = match outcome {
                PassOutcome::Exhausted { from, to } if proves => (Coverage::Since(from), to),
                PassOutcome::Complete {
                    to,
                    window,
                    fell_back,
                } => (Coverage::Everything { window, fell_back }, to),
                PassOutcome::CutShort { at } => break (at, Stopped::CutShort),
                PassOutcome::Exhausted { to: at, .. } | PassOutcome::Progress { at } => {
                    break (at, Stopped::Unproven);
                }
            };
            return Ok(Self::Finished(Finished {
                coverage,
                to,
                changes,
            }));
        };
        Ok(Self::Unfinished(Unfinished {
            seen: Seen(changes),
            resume,
            why,
        }))
    }
}

#[cfg(test)]
#[path = "collected_tests.rs"]
mod tests;
