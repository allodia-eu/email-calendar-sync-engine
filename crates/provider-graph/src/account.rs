//! The Graph adapter as an [`Account`]: its mail as a [`MailFeed`], one scope for each folder.
//!
//! It is a source to read from: what it reports is true, and what it does not report proves
//! nothing. Microsoft documents that a delta answer may lack a change it has already accepted
//! (`graph.md`), so the feed's guarantee is [`FeedGuarantee::MayLag`], and no pass of it makes a
//! [`Finished`](engine_provider::Finished).
//!
//! [`Provider::mail_feed`](engine_provider::Provider::mail_feed) does not offer it, so
//! `engine-sync` reads Graph mail through `stream_email`. Both read their pages from
//! [`mail_pass`](crate::mail_pass), and take and return the same cursors.

use std::{collections::HashSet, sync::Arc};

use engine_core::{
    error::FailureClass,
    ids::{AccountId, MailboxId, ProviderKey},
    sync::{MailboxWindows, SyncScope},
};
use engine_provider::{
    Account, AccountInfo, Checkpoint, FeedChanges, FeedGuarantee, FeedItem, FeedPass, FeedScope,
    FeedTuning, ListedAfter, MailFeed, PassFailure, PassOutcome, ProviderError, RAW_STATE_FEED,
    SyncKind, refuse_mismatch,
};
use futures_util::StreamExt;

use crate::{
    GraphProvider,
    error::GraphError,
    mail_pass::{self, Asked, DeltaEnd, End, Step},
    readable::Unreadable,
};

/// A Graph mailbox's mail as a feed, for one account of the host.
///
/// Its feed's cursors are those `Provider::stream_email` stores, in both directions, so a host
/// changes from one to the other without a new sync. It offers no writes: a host edits through the
/// [`GraphProvider`], or through a [`Bridged`](engine_provider::Bridged) one.
#[derive(Debug, Clone)]
pub struct GraphAccount {
    provider: Arc<GraphProvider>,
    account: AccountId,
    folders: Vec<MailboxId>,
}

impl GraphAccount {
    /// `provider`, serving the host's `account`: the mail of the folder it is bound to.
    #[must_use]
    pub fn new(provider: impl Into<Arc<GraphProvider>>, account: AccountId) -> Self {
        let provider = provider.into();
        let folders = vec![provider.folder().clone()];
        Self {
            provider,
            account,
            folders,
        }
    }

    /// Reads the mail of `folders`, the list the host last read, in place of the one folder the
    /// provider is bound to. A folder named twice is one scope. One that appears later takes a
    /// new feed.
    #[must_use]
    pub fn with_folders(mut self, mut folders: Vec<MailboxId>) -> Self {
        let mut named = HashSet::new();
        folders.retain(|folder| named.insert(folder.clone()));
        self.folders = folders;
        self
    }

    fn scope(&self, folder: &MailboxId) -> FeedScope {
        let scope = SyncScope::GraphFolder {
            account: self.account.clone(),
            folder: folder.clone(),
        };
        FeedScope::new(scope, RAW_STATE_FEED)
    }
}

impl Account for GraphAccount {
    fn info(&self) -> AccountInfo {
        AccountInfo {
            account: self.account.clone(),
        }
    }

    fn mail_feed(&self) -> Option<&dyn MailFeed> {
        Some(self)
    }
}

impl MailFeed for GraphAccount {
    fn scopes(&self) -> Vec<FeedScope> {
        self.folders
            .iter()
            .map(|folder| self.scope(folder))
            .collect()
    }

    fn scope_for(&self, folder: &MailboxId) -> Option<FeedScope> {
        self.folders.contains(folder).then(|| self.scope(folder))
    }

    fn guarantee(&self) -> FeedGuarantee {
        FeedGuarantee::MayLag
    }

    fn pass<'a>(
        &'a self,
        scope: &'a FeedScope,
        from: Option<&'a Checkpoint>,
        window: MailboxWindows,
        tuning: FeedTuning,
    ) -> FeedPass<'a> {
        if let Some(refused) = refuse_mismatch(self, scope, from) {
            return refused;
        }
        let SyncScope::GraphFolder { folder, .. } = scope.scope() else {
            return FeedPass::refused(PassFailure::InvalidCursor);
        };
        let asked = Asked {
            folder,
            cursor: from.map(Checkpoint::state),
            floor: window.window_for(folder).floor(),
            fetch_batch: tuning.fetch_batch,
            unreadable: Unreadable::Named,
            back_whole: true,
        };
        let mut steps = mail_pass::steps(&self.provider, asked);
        FeedPass::new(Box::pin(async_stream::try_stream! {
            while let Some(step) = steps.next().await {
                match step.map_err(|error| PassFailure::Failed(error.into()))? {
                    Step::Changes { kind, changes, standing } => {
                        let changes = as_last_named(changes, &standing);
                        for item in items(kind, changes, tuning.chunk_size) {
                            yield item;
                        }
                    }
                    Step::End(end) => yield FeedItem::End(outcome(scope, from, end)?),
                }
            }
        }))
    }
}

/// What `end` says of a pass over `scope` from `from`.
///
/// Nothing within a pass is a checkpoint: Graph documents the link that ends a round as the one to
/// save, and says nothing of how long a page's link lasts. So a round that ends without one leaves
/// nowhere to go on from, and fails.
fn outcome(
    scope: &FeedScope,
    from: Option<&Checkpoint>,
    end: End,
) -> Result<PassOutcome, PassFailure> {
    let at = |state| Checkpoint::new(scope.clone(), state);
    Ok(match (end, from) {
        (
            End::Delta {
                end: DeltaEnd::NoLink,
                ..
            }
            | End::Listing { linked: false, .. },
            _,
        ) => return Err(PassFailure::Failed(no_link())),
        (
            End::Delta {
                to,
                end: DeltaEnd::MaybeCut,
            },
            _,
        ) => PassOutcome::Progress { at: at(to) },
        (End::Delta { to, .. }, Some(from)) => PassOutcome::Exhausted {
            from: from.clone(),
            to: at(to),
        },
        // Whether the window was proven whole changes nothing here: a listing may lag, so its keys
        // are no present set either way.
        (End::Delta { to, .. } | End::Listing { to, .. }, from) => PassOutcome::Listed {
            at: at(to),
            after: match from {
                Some(_) => ListedAfter::LostCheckpoint,
                None => ListedAfter::NoCheckpoint,
            },
        },
    })
}

/// A round whose last page names no delta link. Unlike another malformed answer it may be whole
/// when it is asked for again.
fn no_link() -> ProviderError {
    let error = GraphError::protocol("the last page of a round has no `@odata.deltaLink`");
    let detail = error.to_string();
    error.carrying(ProviderError::new(FailureClass::Retryable, detail))
}

/// A page's `changes`, each message as the page last named it: `standing` are those whose last
/// entry is no `@removed`.
///
/// Within an item nothing says which came first, and a reader may apply its removals last.
fn as_last_named(mut changes: FeedChanges, standing: &HashSet<ProviderKey>) -> FeedChanges {
    changes.removed.retain(|key| !standing.contains(key));
    if changes.removed.is_empty() {
        return changes;
    }
    let gone: HashSet<_> = changes.removed.iter().collect();
    changes.changed.retain(|full| !gone.contains(full.id.key()));
    changes.patched.retain(|change| !gone.contains(&change.key));
    changes.present.retain(|key| !gone.contains(key));
    changes
}

/// `changes` as feed items of at most `size` messages; none when nothing changed.
fn items(kind: SyncKind, changes: FeedChanges, size: usize) -> Vec<FeedItem> {
    if changes.is_empty() {
        return Vec::new();
    }
    let items = changes.split(size).into_iter();
    items.map(|item| FeedItem::Changes(kind, item)).collect()
}

#[cfg(test)]
#[path = "account_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "account_parity_tests.rs"]
mod parity_tests;
