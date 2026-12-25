//! One handle per authorised remote store, every capability behind one accessor.
//!
//! An absent capability family is `None`. A present one may still refuse one request or one
//! guarantee with a typed unsupported answer ([`NotApplied::Unsupported`](crate::NotApplied)),
//! so a caller never takes "has mail writes" for "has every safe write".
//!
//! One adapter serves every kind of host: a sync host reads the feed, a direct host asks for
//! pages, a transfer host reads the feed and imports. An adapter with no `Account` of its own is
//! served by [`Bridged`](crate::Bridged), which claims less.

use async_trait::async_trait;
use engine_core::{
    ids::{AccountId, MailboxId},
    sync::MailboxWindows,
};

use crate::{
    Checkpoint, FeedPass, FeedScope, MailEdit, MailEditReceipt, MailQueries, WriteEvidence,
};

/// What an account is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountInfo {
    /// The host's durable account.
    pub account: AccountId,
}

/// One authorised remote store.
pub trait Account: Send + Sync + 'static {
    /// What it is.
    fn info(&self) -> AccountInfo;
    /// Changes since a checkpoint.
    fn mail_feed(&self) -> Option<&dyn MailFeed> {
        None
    }
    /// Lists answered by the server.
    fn mail_queries(&self) -> Option<&dyn MailQueries> {
        None
    }
    /// Changes to messages.
    fn mail_writes(&self) -> Option<&dyn MailWrites> {
        None
    }
    /// Silent import of existing messages.
    #[cfg(feature = "import")]
    fn importers(&self) -> Option<&dyn crate::import::MailImporter> {
        None
    }
}

/// What a feed can prove about how its passes end.
///
/// A level added later is one a reader does not know, and is read as proving nothing: compare
/// with the level you need, or ask [`proves_absence`](Self::proves_absence).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum FeedGuarantee {
    /// The adapter emits the terminal outcome where it knows the upstream pass ended:
    /// [`PassOutcome::Exhausted`](crate::PassOutcome::Exhausted) and
    /// [`PassOutcome::CutShort`](crate::PassOutcome::CutShort) mean what they say.
    EndsExplicitly,
    /// The adapter cannot tell a whole delta from one that stopped early, so a delta ends as
    /// [`PassOutcome::Progress`](crate::PassOutcome::Progress) at best. A snapshot that says it is
    /// [`PassOutcome::Complete`](crate::PassOutcome::Complete) still is.
    ProgressOnly,
    /// The adapter emits the terminal outcome where it knows the server's answer ended, and the
    /// server documents that its answers may lag behind what it has accepted. Everything it
    /// reports is true and a later pass reports what was late, so it is good enough to copy from.
    /// Where a delta may also have been cut, it ends as
    /// [`PassOutcome::Progress`](crate::PassOutcome::Progress): what was cut is in no later pass,
    /// and takes a new listing. It is never enough to judge whether a write landed: one accepted a
    /// moment ago may be missing
    /// from a pass asked for after it returned. So neither
    /// [`PassOutcome::Exhausted`](crate::PassOutcome::Exhausted) nor
    /// [`PassOutcome::Complete`](crate::PassOutcome::Complete) of such a feed makes a
    /// [`Finished`](crate::Finished).
    MayLag,
}

impl FeedGuarantee {
    /// Whether every pass of the feed that reaches its end may be decided from, a delta included:
    /// what it does not report did not happen before it was asked for.
    #[must_use]
    pub const fn proves_absence(self) -> bool {
        match self {
            Self::EndsExplicitly => true,
            Self::ProgressOnly | Self::MayLag => false,
        }
    }

    /// Whether a snapshot it calls complete is.
    pub(crate) const fn proves_snapshots(self) -> bool {
        match self {
            Self::EndsExplicitly | Self::ProgressOnly => true,
            Self::MayLag => false,
        }
    }
}

/// How a pass batches its fetches and its items.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FeedTuning {
    /// Objects per round trip (`0`: the protocol maximum).
    pub fetch_batch: usize,
    /// Messages per changes item (`0`: one item per batch).
    pub chunk_size: usize,
}

/// Changes since a checkpoint.
pub trait MailFeed: Send + Sync {
    /// The scopes a cursor of this feed may be bound to: every one [`pass`](Self::pass) accepts.
    ///
    /// It asks the server nothing. A feed of a protocol that syncs mail per folder is bound to
    /// its folders when it is made, one or the list its host last read, and answers one scope for
    /// each; a folder that appears later takes a new feed.
    fn scopes(&self) -> Vec<FeedScope>;
    /// The scope whose pass lists `folder`'s mail: the folder's own, or one holding more. A
    /// host keeps the messages whose memberships name the folder. `None` when this feed does
    /// not reach the folder.
    fn scope_for(&self, folder: &MailboxId) -> Option<FeedScope>;
    /// What its outcomes prove.
    fn guarantee(&self) -> FeedGuarantee;
    /// A pass over `scope` from `from` (a snapshot when `None`), within `window`.
    ///
    /// A checkpoint bound to another scope or feed version, or a scope this feed does not
    /// offer, is refused before any I/O
    /// ([`PassFailure::InvalidCursor`](crate::PassFailure::InvalidCursor)).
    fn pass<'a>(
        &'a self,
        scope: &'a FeedScope,
        from: Option<&'a Checkpoint>,
        window: MailboxWindows,
        tuning: FeedTuning,
    ) -> FeedPass<'a>;
}

/// The refusal every feed gives a scope it does not offer, or a checkpoint of another scope or
/// feed version: a pass that fails with
/// [`PassFailure::InvalidCursor`](crate::PassFailure::InvalidCursor) before any I/O. `None` when
/// both fit. A feed calls it first in [`MailFeed::pass`].
#[must_use]
pub fn refuse_mismatch<'a>(
    feed: &dyn MailFeed,
    scope: &FeedScope,
    from: Option<&Checkpoint>,
) -> Option<FeedPass<'a>> {
    let offered = feed.scopes().contains(scope);
    let bound = from.is_none_or(|c| c.scope() == scope);
    (!offered || !bound).then(|| FeedPass::refused(crate::PassFailure::InvalidCursor))
}

/// Changes to messages.
#[async_trait]
pub trait MailWrites: Send + Sync {
    /// Applies `edits` in order. One edit is answered by its own evidence; several, or none, by
    /// [`WriteEvidence::Partial`], each settled by its own target.
    ///
    /// `unless_changed_since` is the state of the read that justified the edits. The first is
    /// applied only if the server still stands there, and each later one only if nothing but the
    /// edits before it has moved the server; one that is not applied for that reason answers
    /// [`NotApplied::Stale`](crate::NotApplied::Stale). A guard refuses a write made on a stale
    /// read. It is not a lock: a server may compare the state when a call starts and store the
    /// change later, so two overlapping writers can both succeed. An adapter whose server cannot
    /// guard a write applies nothing and answers
    /// [`NotApplied::Unsupported`](crate::NotApplied::Unsupported).
    ///
    /// The evidence is the answer of the whole call. A caller that drops the future before it
    /// returns has none for any of the edits, not even one the server had already answered, and
    /// treats every one as [`WriteEvidence::Unknown`].
    async fn edit(
        &self,
        edits: &[MailEdit],
        unless_changed_since: Option<&Checkpoint>,
    ) -> WriteEvidence<MailEditReceipt>;
}
