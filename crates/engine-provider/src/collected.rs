//! A pass collected for a host that **decides** from it, for example that a write of its own did
//! not land.
//!
//! Absence proves something only when a pass reached its end, so an incomplete one is another type.

use core::fmt;

use engine_core::{
    ids::{MailboxId, ProviderKey},
    mail::{MailStateChange, Message},
    sync::MailboxWindows,
    time::{CalendarDate, UtcDateTime},
};

use crate::{
    Checkpoint, FeedChanges, FeedGuarantee, FeedItem, FeedPass, FeedScope, FeedTuning, ListedAfter,
    MailFeed, NetChanges, PassFailure, PassOutcome, ProviderError,
};

/// What a finished pass covered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Coverage {
    /// Every change from this baseline to [`Finished::to`].
    Since(Checkpoint),
    /// Everything the scope holds within `window`, named by [`FeedChanges::present`]. A message
    /// named there and in neither `changed` nor `patched` had not changed since the reader's
    /// last pass when this one began. One the reader does not hold came while the pass ran, or
    /// lies on the edge of the window, where a server's day may start at another hour than ours.
    Everything {
        /// The coverage of the content.
        window: MailboxWindows,
        /// Whether a baseline was given, and the feed listed everything instead of a delta from
        /// it.
        fell_back: bool,
    },
}

/// A pass that reached its end.
///
/// It holds every change the server had accepted before [`Collected::read`] was called: an
/// adapter whose server ends a paged walk earlier walks on until it does, and one that cannot
/// tell yields none. So a host deciding about a write of its own asks for the pass after that
/// write returned, and keeps no `Finished` across a write. No read covers a write that got no
/// answer and may still be running.
///
/// Only a `Finished` may be decided from, and only [`Collected::read`] makes one, from a feed it
/// asks itself. An incomplete pass is an [`Unfinished`]: what it saw, and where to resume. The two
/// share no type, so no match arm, wildcard or not, can hand an incomplete pass to a function that
/// takes a `Finished`.
///
/// Each refused example below follows one that compiles and differs from it in the refused step
/// alone, so a renamed item breaks the first of the two. An unfinished pass is recorded, not
/// decided from:
///
/// ```
/// use engine_provider::{Collected, Finished, Unfinished};
/// fn decide(_: &Finished) {}
/// fn record(_: &Unfinished) {}
/// fn host(pass: Collected) {
///     match pass {
///         Collected::Finished(finished) => decide(&finished),
///         Collected::Unfinished(unfinished) => record(&unfinished),
///     }
/// }
/// ```
///
/// ```compile_fail,E0308
/// use engine_provider::{Collected, Finished, Unfinished};
/// fn decide(_: &Finished) {}
/// fn record(_: &Unfinished) {}
/// fn host(pass: Collected) {
///     match pass {
///         Collected::Finished(finished) => decide(&finished),
///         Collected::Unfinished(unfinished) => decide(&unfinished),
///     }
/// }
/// ```
///
/// A wildcard arm holds a [`Collected`], which cannot be decided from either:
///
/// ```
/// use engine_provider::{Collected, Finished};
/// fn decide(_: &Finished) {}
/// fn host(pass: Collected) {
///     match pass {
///         Collected::Finished(finished) => decide(&finished),
///         other => drop(other),
///     }
/// }
/// ```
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
/// What an unfinished pass saw is not a set of changes:
///
/// ```
/// use engine_provider::{Finished, Unfinished};
/// fn host(finished: Finished, unfinished: Unfinished) {
///     let _ = finished.changes();
///     let _ = unfinished.seen();
/// }
/// ```
///
/// ```compile_fail,E0599
/// use engine_provider::{Finished, Unfinished};
/// fn host(finished: Finished, unfinished: Unfinished) {
///     let _ = finished.changes();
///     let _ = unfinished.changes();
/// }
/// ```
///
/// One item of a pass is no pass:
///
/// ```
/// use engine_provider::{FeedItem, Finished};
/// fn decide(_: &Finished) {}
/// fn host(item: FeedItem, finished: Finished) {
///     decide(&finished);
/// }
/// ```
///
/// ```compile_fail,E0308
/// use engine_provider::{FeedItem, Finished};
/// fn decide(_: &Finished) {}
/// fn host(item: FeedItem, finished: Finished) {
///     decide(&item);
/// }
/// ```
///
/// No host can write one out, not even from the fields of another:
///
/// ```
/// use engine_provider::Finished;
/// fn host(finished: Finished) -> Finished {
///     finished
/// }
/// ```
///
/// ```compile_fail,E0451
/// use engine_provider::Finished;
/// fn host(finished: Finished) -> Finished {
///     Finished { ..finished }
/// }
/// ```
///
/// Nor turn a stream of its own into one, short of implementing [`MailFeed`], which is an
/// adapter's promise to keep. The function that does is private (the tests of this module call it
/// by the same name):
///
/// ```
/// # async fn host(mut pass: engine_provider::FeedPass<'_>) {
/// let _ = pass.next().await;
/// # }
/// ```
///
/// ```compile_fail,E0624
/// # async fn host(mut pass: engine_provider::FeedPass<'_>) {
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

    /// Whether this pass over `feed` reports a message in `folder` that the server holds as
    /// received at `received`. A host asks before it concludes anything from a message's absence:
    /// that it is not in the folder, or, after a delta, that it did not change there since the
    /// baseline.
    ///
    /// A pass over another folder's scope says nothing about it, and neither does a snapshot
    /// whose window does not surely reach back to it. So under a window with a floor, a message
    /// is covered from the day after that floor, because a server may read the floor in a time
    /// zone of its own, and one of unknown date (`None`) is not. A pass that names an
    /// [unreadable](FeedChanges::unreadable) message covers none: the message looked for may be
    /// that one.
    #[must_use]
    pub fn covers(
        &self,
        feed: &dyn MailFeed,
        folder: &MailboxId,
        received: Option<UtcDateTime>,
    ) -> bool {
        if !self.changes.unreadable.is_empty()
            || feed.scope_for(folder).as_ref() != Some(self.to.scope())
        {
            return false;
        }
        let floor = match &self.coverage {
            Coverage::Since(_) => None,
            Coverage::Everything { window, .. } => window.window_for(folder).floor(),
        };
        let Some(floor) = floor else {
            return true;
        };
        received
            .and_then(|at| CalendarDate::new(at.year(), at.month(), at.day()).ok())
            .is_some_and(|day| day > floor)
    }
}

/// What an unfinished pass delivered. The checkpoint to resume from lies behind all of it, so it
/// is recorded before resuming. Each entry was true of the server when it was read; nothing
/// follows from an entry's absence, and after [`Stopped::Listed`] a later pass may not make up for
/// it.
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

    /// Messages listed whose answer could not be read ([`FeedChanges::unreadable`]).
    #[must_use]
    pub fn unreadable(&self) -> &[ProviderKey] {
        &self.0.unreadable
    }
}

/// Why a pass did not finish.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stopped {
    /// The delta stopped before the server's changes did.
    CutShort,
    /// The feed cannot prove where its deltas end.
    Unproven,
    /// The feed listed the scope instead of its changes, and cannot prove the listing whole
    /// ([`PassOutcome::Listed`]). The listing may have begun in an unfinished pass this one
    /// resumes.
    ///
    /// A host records what it saw and resumes, like after any unfinished pass, and deletes nothing
    /// for being absent from it. After [`ListedAfter::NoCheckpoint`], a host whose copy was empty
    /// when the listing began lost nothing. After [`ListedAfter::LostCheckpoint`], or over a copy
    /// that held messages, what the server destroyed between the host's last checkpoint and the
    /// start of the listing is in neither [`Seen::destroyed`] nor any later pass: the host notes
    /// that its copy may hold messages the server no longer has, and lets nothing rest on their
    /// presence. That lasts until a [`Finished`] covers [everything](Coverage::Everything).
    Listed(ListedAfter),
    /// The stream ended or failed without an outcome, after a checkpoint.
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

/// Why [`Collected::read`] has no pass to hand over, and how far it got.
#[derive(Debug)]
pub struct ReadFailure {
    /// The failure. Its error says whether, and when, to ask again.
    pub failure: PassFailure,
    /// What had arrived, and the checkpoint behind it, when the pass reached one before it
    /// failed: a host records it and resumes there rather than at the baseline it asked from, so
    /// a long delta throttled late does not start over each time.
    pub reached: Option<Unfinished>,
}

impl fmt::Display for ReadFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.failure.fmt(f)
    }
}

impl core::error::Error for ReadFailure {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        self.failure.source()
    }
}

impl Collected {
    /// Asks `feed` for a pass over `scope` from `from` and drains it.
    ///
    /// The whole pass is held in memory, and a delta the server cannot calculate becomes a
    /// snapshot: every message in the window. A host with a large window and little memory drives
    /// the [`FeedPass`] itself.
    ///
    /// # Errors
    ///
    /// The pass's failure, with what had arrived; [`PassFailure::Interrupted`] only when no
    /// checkpoint arrived; a permanent failure when the feed answers for another scope or
    /// baseline than asked.
    pub async fn read(
        feed: &dyn MailFeed,
        scope: &FeedScope,
        from: Option<&Checkpoint>,
        window: MailboxWindows,
        tuning: FeedTuning,
    ) -> Result<Self, Box<ReadFailure>> {
        let elsewhere = || {
            Box::new(ReadFailure {
                failure: PassFailure::Failed(ProviderError::permanent(
                    "the feed answered for another scope or baseline than asked",
                )),
                reached: None,
            })
        };
        let proves = feed.guarantee() == FeedGuarantee::EndsExplicitly;
        let collected = match Self::collect(feed.pass(scope, from, window, tuning), proves).await {
            Ok(collected) => collected,
            Err(failed) => {
                let foreign = |part: &Unfinished| part.resume.scope() != scope;
                return Err(match &failed.reached {
                    Some(part) if foreign(part) => elsewhere(),
                    _ => failed,
                });
            }
        };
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
            Err(elsewhere())
        }
    }

    async fn collect(mut pass: FeedPass<'_>, proves: bool) -> Result<Self, Box<ReadFailure>> {
        let mut changes = NetChanges::default();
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
                Err(failure) => {
                    let reached = pass.last().map(|at| Unfinished {
                        seen: Seen(changes.into_changes()),
                        resume: at.clone(),
                        why: Stopped::Interrupted,
                    });
                    return Err(Box::new(ReadFailure { failure, reached }));
                }
            };
            let (coverage, to) = match outcome {
                PassOutcome::Exhausted { from, to } if proves => (Coverage::Since(from), to),
                PassOutcome::Complete {
                    to,
                    window,
                    fell_back,
                } => (Coverage::Everything { window, fell_back }, to),
                PassOutcome::CutShort { at } => break (at, Stopped::CutShort),
                PassOutcome::Listed { at, after } => break (at, Stopped::Listed(after)),
                PassOutcome::Exhausted { to: at, .. } | PassOutcome::Progress { at } => {
                    break (at, Stopped::Unproven);
                }
            };
            return Ok(Self::Finished(Finished {
                coverage,
                to,
                changes: changes.into_changes(),
            }));
        };
        Ok(Self::Unfinished(Unfinished {
            seen: Seen(changes.into_changes()),
            resume,
            why,
        }))
    }
}

#[cfg(test)]
#[path = "collected_tests.rs"]
mod tests;
