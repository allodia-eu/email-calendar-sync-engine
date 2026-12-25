//! A pass handed on as it arrives, for a host that records it page by page.
//!
//! [`Collected`](super::Collected) holds a whole pass, and a first sync is the whole mailbox. Here
//! each step is the host's to record and drop, and the end is judged by the same rule: only a
//! [`FinishedPages`] permits a conclusion from what the steps did not name.

use engine_core::{ids::MailboxId, sync::MailboxWindows, time::UtcDateTime};

use super::{Asked, Coverage, Stopped, conclude};
use crate::{
    Checkpoint, FeedChanges, FeedGuarantee, FeedItem, FeedPass, FeedScope, FeedTuning, MailFeed,
    PassFailure, SyncKind,
};

/// A pass over a feed, read step by step.
///
/// # Examples
///
/// ```
/// # use engine_core::sync::MailboxWindows;
/// # use engine_provider::{Checkpoint, FeedScope, FeedTuning, FinishedPages, MailFeed};
/// # use engine_provider::{FeedChanges, PagedPass, PagedStep, PassFailure};
/// # fn record(_: FeedChanges) {}
/// # fn store(_: &Checkpoint) {}
/// # fn delete_what_was_not_listed(_: &FinishedPages) {}
/// # async fn host(
/// #     feed: &dyn MailFeed,
/// #     scope: &FeedScope,
/// #     all: MailboxWindows,
/// # ) -> Result<(), PassFailure> {
/// let mut pass = PagedPass::start(feed, scope, None, all, FeedTuning::default());
/// loop {
///     match pass.next().await? {
///         PagedStep::Changes(_, changes) => record(changes),
///         PagedStep::Checkpoint(at) => store(&at),
///         PagedStep::Finished(proof) => {
///             delete_what_was_not_listed(&proof);
///             store(proof.to());
///             return Ok(());
///         }
///         PagedStep::Unfinished(part) => {
///             store(part.resume());
///             return Ok(());
///         }
///     }
/// }
/// # }
/// ```
#[derive(Debug)]
pub struct PagedPass<'a> {
    pass: FeedPass<'a>,
    guarantee: FeedGuarantee,
    asked: Asked<'a>,
    /// Whether it named a message it could not read or was not given.
    unread: bool,
    /// What the pass failed with. It has no further step.
    failed: Option<PassFailure>,
}

/// One step of a [`PagedPass`].
#[derive(Debug, Clone, PartialEq)]
pub enum PagedStep {
    /// Changes, to be recorded in the order they come: a later step overrules an earlier one.
    Changes(SyncKind, FeedChanges),
    /// The place to resume from once everything before it is recorded.
    Checkpoint(Checkpoint),
    /// The pass reached its end: what its steps did not name, within what it covers, is not there.
    Finished(FinishedPages),
    /// It did not. Record where to resume, and conclude nothing.
    Unfinished(UnfinishedPages),
}

/// The proof that a [`PagedPass`] reached its end: a [`Finished`](super::Finished) whose changes
/// were handed on before it. Only a [`PagedPass`] makes one, from a feed it asked itself:
///
/// ```
/// use engine_provider::{FinishedPages, UnfinishedPages};
/// fn decide(_: &FinishedPages) {}
/// fn host(proof: FinishedPages, part: UnfinishedPages) {
///     decide(&proof);
/// }
/// ```
///
/// ```compile_fail,E0308
/// use engine_provider::{FinishedPages, UnfinishedPages};
/// fn decide(_: &FinishedPages) {}
/// fn host(proof: FinishedPages, part: UnfinishedPages) {
///     decide(&part);
/// }
/// ```
///
/// ```compile_fail,E0451
/// use engine_provider::FinishedPages;
/// fn host(proof: FinishedPages) -> FinishedPages {
///     FinishedPages { ..proof }
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinishedPages {
    coverage: Coverage,
    to: Checkpoint,
    unread: bool,
}

impl FinishedPages {
    /// What the pass covered.
    #[must_use]
    pub fn coverage(&self) -> &Coverage {
        &self.coverage
    }

    /// The checkpoint to continue with.
    #[must_use]
    pub fn to(&self) -> &Checkpoint {
        &self.to
    }

    /// [`Finished::covers`](super::Finished::covers), for this pass.
    #[must_use]
    pub fn covers(
        &self,
        feed: &dyn MailFeed,
        folder: &MailboxId,
        received: Option<UtcDateTime>,
    ) -> bool {
        !self.unread && self.coverage.reaches(&self.to, feed, folder, received)
    }
}

/// How a [`PagedPass`] ended that did not reach its end. What it handed on was true when it was
/// read; nothing follows from what it did not name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnfinishedPages {
    resume: Checkpoint,
    why: Stopped,
}

impl UnfinishedPages {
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

impl<'a> PagedPass<'a> {
    /// Asks `feed` for a pass over `scope` from `from` ([`MailFeed::pass`]).
    #[must_use]
    pub fn start(
        feed: &'a dyn MailFeed,
        scope: &'a FeedScope,
        from: Option<&'a Checkpoint>,
        window: MailboxWindows,
        tuning: FeedTuning,
    ) -> Self {
        Self {
            pass: feed.pass(scope, from, window.clone(), tuning),
            guarantee: feed.guarantee(),
            asked: Asked {
                scope,
                from,
                window,
            },
            unread: false,
            failed: None,
        }
    }

    /// The next step. [`PagedStep::Finished`] and [`PagedStep::Unfinished`] are the last.
    ///
    /// # Errors
    ///
    /// The pass's failure: what came before it stands, up to the last checkpoint handed on.
    /// [`PassFailure::Interrupted`] only when no checkpoint was; a permanent failure when the feed
    /// answers for another scope, baseline or window than asked. It is the pass's last word: every
    /// further call returns it again, without its source chain.
    pub async fn next(&mut self) -> Result<PagedStep, PassFailure> {
        if let Some(failure) = &self.failed {
            return Err(again(failure));
        }
        let step = self.step().await;
        if let Err(failure) = &step {
            self.failed = Some(again(failure));
        }
        step
    }

    async fn step(&mut self) -> Result<PagedStep, PassFailure> {
        let outcome = match self.pass.next().await {
            Ok(FeedItem::Changes(kind, changes)) => {
                self.unread |= !(changes.unreadable.is_empty() && changes.withheld.is_empty());
                return Ok(PagedStep::Changes(kind, changes));
            }
            Ok(FeedItem::Checkpoint(at)) => {
                self.asked.check(&at, None)?;
                return Ok(PagedStep::Checkpoint(at));
            }
            Ok(FeedItem::End(outcome)) => outcome,
            Err(PassFailure::Interrupted { last: Some(resume) }) => {
                self.asked.check(&resume, None)?;
                let why = Stopped::Interrupted;
                return Ok(PagedStep::Unfinished(UnfinishedPages { resume, why }));
            }
            Err(failure) => return Err(failure),
        };
        match conclude(outcome, self.guarantee) {
            Ok((coverage, to)) => {
                self.asked.check(&to, Some(&coverage))?;
                Ok(PagedStep::Finished(FinishedPages {
                    coverage,
                    to,
                    unread: self.unread,
                }))
            }
            Err((resume, why)) => {
                self.asked.check(&resume, None)?;
                Ok(PagedStep::Unfinished(UnfinishedPages { resume, why }))
            }
        }
    }
}

/// `failure`, to be returned once more: everything a caller branches on, but not its source.
fn again(failure: &PassFailure) -> PassFailure {
    match failure {
        PassFailure::InvalidCursor => PassFailure::InvalidCursor,
        PassFailure::Failed(error) => PassFailure::Failed(error.reworded(error.detail())),
        PassFailure::Interrupted { last } => PassFailure::Interrupted { last: last.clone() },
    }
}

#[cfg(test)]
#[path = "collected_paged_tests.rs"]
mod tests;
