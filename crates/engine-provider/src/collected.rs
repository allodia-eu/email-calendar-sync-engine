//! A pass collected for a host that **decides** from it, for example that a write of its own did
//! not land.
//!
//! Absence proves something only when a pass reached its end, so an incomplete one is another type.

use core::fmt;

use engine_core::{
    ids::MailboxId,
    mail::Message,
    sync::MailboxWindows,
    time::{CalendarDate, UtcDateTime},
};

use crate::{
    Checkpoint, FeedChanges, FeedGuarantee, FeedItem, FeedPass, FeedScope, FeedTuning, ListedAfter,
    MailFeed, NetChanges, PassFailure, PassOutcome, ProviderError,
};

#[path = "collected_unfinished.rs"]
mod unfinished;
pub use unfinished::{Seen, SeenParts, Stopped, Unfinished};

#[path = "collected_paged.rs"]
mod paged;
pub use paged::{FinishedPages, PagedPass, PagedStep, UnfinishedPages};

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
/// let proves = engine_provider::FeedGuarantee::EndsExplicitly;
/// let _ = engine_provider::Collected::collect(pass, proves, |m| m).await;
/// # }
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct Finished<T = Message> {
    coverage: Coverage,
    to: Checkpoint,
    changes: FeedChanges<T>,
}

impl<T> Finished<T> {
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
    pub fn changes(&self) -> &FeedChanges<T> {
        &self.changes
    }

    /// The changes, by value.
    #[must_use]
    pub fn into_changes(self) -> FeedChanges<T> {
        self.changes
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
    /// [unreadable](FeedChanges::unreadable) or [withheld](FeedChanges::withheld) message covers
    /// none: the message looked for may be that one.
    #[must_use]
    pub fn covers(
        &self,
        feed: &dyn MailFeed,
        folder: &MailboxId,
        received: Option<UtcDateTime>,
    ) -> bool {
        self.changes.unreadable.is_empty()
            && self.changes.withheld.is_empty()
            && self.coverage.reaches(&self.to, feed, folder, received)
    }
}

impl Coverage {
    /// Whether a pass that covered this up to `to` reports a message in `folder` received at
    /// `received`, if it could read every message ([`Finished::covers`]).
    fn reaches(
        &self,
        to: &Checkpoint,
        feed: &dyn MailFeed,
        folder: &MailboxId,
        received: Option<UtcDateTime>,
    ) -> bool {
        if feed.scope_for(folder).as_ref() != Some(to.scope()) {
            return false;
        }
        let floor = match self {
            Self::Since(_) => None,
            Self::Everything { window, .. } => window.window_for(folder).floor(),
        };
        let Some(floor) = floor else {
            return true;
        };
        received
            .and_then(|at| CalendarDate::new(at.year(), at.month(), at.day()).ok())
            .is_some_and(|day| day > floor)
    }
}

/// What `outcome` proves, coming from a feed of `guarantee`: what the pass covered and the
/// checkpoint to continue with, or where to resume and why it proves nothing.
fn conclude(
    outcome: PassOutcome,
    guarantee: FeedGuarantee,
) -> Result<(Coverage, Checkpoint), (Checkpoint, Stopped)> {
    match outcome {
        PassOutcome::Exhausted { from, to } if guarantee.proves_absence() => {
            Ok((Coverage::Since(from), to))
        }
        PassOutcome::Exhausted { to, .. } if guarantee == FeedGuarantee::MayLag => {
            Err((to, Stopped::MayLag))
        }
        PassOutcome::Exhausted { to: at, .. } | PassOutcome::Progress { at } => {
            Err((at, Stopped::Unproven))
        }
        PassOutcome::Complete {
            to,
            window,
            fell_back,
        } if guarantee.proves_snapshots() => Ok((Coverage::Everything { window, fell_back }, to)),
        PassOutcome::Complete { to, fell_back, .. } => {
            let after = if fell_back {
                ListedAfter::LostCheckpoint
            } else {
                ListedAfter::NoCheckpoint
            };
            Err((to, Stopped::Listed(after)))
        }
        PassOutcome::CutShort { at } => Err((at, Stopped::CutShort)),
        PassOutcome::Listed { at, after } => Err((at, Stopped::Listed(after))),
    }
}

/// What a pass was asked, for its answer to be held to.
#[derive(Debug)]
struct Asked<'a> {
    scope: &'a FeedScope,
    from: Option<&'a Checkpoint>,
    window: MailboxWindows,
}

impl Asked<'_> {
    /// Refuses an answer up to `at`, covering `coverage` where it proves anything, that is for
    /// another scope, baseline or window. A snapshot of a narrower window would have the older
    /// mail deleted for being absent, and the window asked recorded as read.
    fn check(&self, at: &Checkpoint, coverage: Option<&Coverage>) -> Result<(), PassFailure> {
        let covered = match coverage {
            Some(Coverage::Since(since)) => Some(since) == self.from,
            Some(Coverage::Everything { window, .. }) => *window == self.window,
            None => true,
        };
        if covered && at.scope() == self.scope {
            return Ok(());
        }
        Err(PassFailure::Failed(ProviderError::permanent(
            "the feed answered for another scope, baseline or window than asked",
        )))
    }
}

/// A whole pass, collected: its messages, or what the host kept of each
/// ([`Collected::read_reduced`]).
#[derive(Debug, Clone, PartialEq)]
#[must_use]
pub enum Collected<T = Message> {
    /// It reached its end: decide from it.
    Finished(Finished<T>),
    /// It did not: record what it saw and resume.
    Unfinished(Unfinished<T>),
}

/// Why [`Collected::read`] has no pass to hand over, and how far it got.
#[derive(Debug)]
pub struct ReadFailure<T = Message> {
    /// The failure. Its error says whether, and when, to ask again.
    pub failure: PassFailure,
    /// What had arrived, and the checkpoint behind it, when the pass reached one before it
    /// failed: a host records it and resumes there rather than at the baseline it asked from, so
    /// a long delta throttled late does not start over each time.
    pub reached: Option<Unfinished<T>>,
}

impl<T> fmt::Display for ReadFailure<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.failure.fmt(f)
    }
}

impl<T: fmt::Debug> core::error::Error for ReadFailure<T> {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        self.failure.source()
    }
}

impl Collected {
    /// Asks `feed` for a pass over `scope` from `from` and drains it.
    ///
    /// The whole pass is held in memory, and a delta the server cannot calculate becomes a
    /// snapshot: every message in the window. A host with a large window and little memory keeps
    /// less of each ([`Collected::read_reduced`]).
    ///
    /// # Errors
    ///
    /// The pass's failure, with what had arrived; [`PassFailure::Interrupted`] only when no
    /// checkpoint arrived; a permanent failure when the feed answers for another scope, baseline
    /// or window than asked.
    pub async fn read(
        feed: &dyn MailFeed,
        scope: &FeedScope,
        from: Option<&Checkpoint>,
        window: MailboxWindows,
        tuning: FeedTuning,
    ) -> Result<Self, Box<ReadFailure>> {
        Self::read_reduced(feed, scope, from, window, tuning, |message| message).await
    }
}

impl<T> Collected<T> {
    /// [`Collected::read`], holding only what `keep` makes of each message.
    ///
    /// `keep` is given every message as it arrives, before the pass is known to finish, and one
    /// listed twice or destroyed later in the pass as well; the changes are netted afterwards, by
    /// the message's id. So `keep` only maps: what it counts or records elsewhere is not netted.
    ///
    /// # Examples
    ///
    /// ```
    /// # use engine_core::sync::MailboxWindows;
    /// # use engine_provider::{Checkpoint, Collected, FeedScope, FeedTuning, MailFeed};
    /// # async fn host(feed: &dyn MailFeed, scope: &FeedScope, from: &Checkpoint, all: MailboxWindows) {
    /// let pass = Collected::read_reduced(feed, scope, Some(from), all, FeedTuning::default(), |m| {
    ///     (m.id, m.size)
    /// });
    /// if let Ok(Collected::Finished(finished)) = pass.await {
    ///     for (id, size) in &finished.changes().changed {
    ///         println!("{} {size:?}", id.key().as_str());
    ///     }
    /// }
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// As [`Collected::read`].
    pub async fn read_reduced(
        feed: &dyn MailFeed,
        scope: &FeedScope,
        from: Option<&Checkpoint>,
        window: MailboxWindows,
        tuning: FeedTuning,
        keep: impl FnMut(Message) -> T,
    ) -> Result<Self, Box<ReadFailure<T>>> {
        let asked = Asked {
            scope,
            from,
            window: window.clone(),
        };
        let checked = |at: &Checkpoint, coverage: Option<&Coverage>| {
            asked.check(at, coverage).map_err(|failure| {
                let reached = None;
                Box::new(ReadFailure { failure, reached })
            })
        };
        let pass = feed.pass(scope, from, window, tuning);
        match Self::collect(pass, feed.guarantee(), keep).await {
            Ok(collected) => {
                match &collected {
                    Self::Finished(done) => checked(&done.to, Some(&done.coverage))?,
                    Self::Unfinished(part) => checked(part.resume(), None)?,
                }
                Ok(collected)
            }
            Err(failed) => {
                if let Some(part) = &failed.reached {
                    checked(part.resume(), None)?;
                }
                Err(failed)
            }
        }
    }

    async fn collect(
        mut pass: FeedPass<'_>,
        guarantee: FeedGuarantee,
        mut keep: impl FnMut(Message) -> T,
    ) -> Result<Self, Box<ReadFailure<T>>> {
        let mut changes = NetChanges::nothing();
        let (resume, why) = loop {
            let outcome = match pass.next().await {
                Ok(FeedItem::Changes(_, more)) => {
                    changes.absorb_reduced(more, &mut keep);
                    continue;
                }
                Ok(FeedItem::Checkpoint(_)) => continue,
                Ok(FeedItem::End(outcome)) => outcome,
                Err(PassFailure::Interrupted { last: Some(at) }) => {
                    break (at, Stopped::Interrupted);
                }
                Err(failure) => {
                    let reached = pass.last().map(|at| {
                        Unfinished::new(changes.into_changes(), at.clone(), Stopped::Interrupted)
                    });
                    return Err(Box::new(ReadFailure { failure, reached }));
                }
            };
            let (coverage, to) = match conclude(outcome, guarantee) {
                Ok(proven) => proven,
                Err(stopped) => break stopped,
            };
            return Ok(Self::Finished(Finished {
                coverage,
                to,
                changes: changes.into_changes(),
            }));
        };
        let seen = changes.into_changes();
        Ok(Self::Unfinished(Unfinished::new(seen, resume, why)))
    }
}

#[cfg(test)]
#[path = "collected_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "collected_reduced_tests.rs"]
mod reduced_tests;
