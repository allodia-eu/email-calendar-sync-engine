//! An [`Account`] over any [`Provider`], claiming only what a `Provider` can prove.
//!
//! [`Provider::stream_email`] yields chunks or errors. A delta that ends silently after the first
//! checkpoint of two looks exactly like a whole delta of one page, so the bridge ends a delta as
//! [`PassOutcome::Progress`], never [`PassOutcome::Exhausted`]. What the stream does prove is
//! kept: a chunk marked cut short ends the pass as [`PassOutcome::CutShort`], and the final chunk
//! of a reconcile as [`PassOutcome::Complete`], or as [`PassOutcome::Listed`] where the adapter
//! marked it [unproven](crate::EmailChunk::unproven), as
//! it may the last chunk of a listing it resumed.
//!
//! It is temporary: an adapter with an `Account` of its own is served by that.

use async_trait::async_trait;
use engine_core::{
    ids::{AccountId, MailboxId},
    sync::{JmapDataType, MailboxWindows, SyncScope},
};
use futures_util::StreamExt;

use crate::{
    Account, AccountInfo, BatchEvidence, Checkpoint, FeedChanges, FeedGuarantee, FeedItem,
    FeedPass, FeedScope, FeedTuning, MailEdit, MailEditReceipt, MailFeed, MailWrites, NotApplied,
    PassFailure, PassMode, PassOutcome, Provider, ProviderError, SyncKind, WriteEvidence,
    account::refuse_mismatch,
};

/// The feed version of a cursor holding the string [`Provider::stream_email`] takes and returns.
/// The bridge and an adapter's own feed share it, so each reads the other's cursors, and those a
/// host stored through the `Provider`.
pub const RAW_STATE_FEED: u16 = 1;

/// A [`Provider`] as an [`Account`].
#[derive(Debug)]
pub struct Bridged<P> {
    provider: P,
    account: AccountId,
}

impl<P: Provider + 'static> Bridged<P> {
    /// Bridges `provider`, which serves `account`.
    #[must_use]
    pub fn new(provider: P, account: AccountId) -> Self {
        Self { provider, account }
    }

    fn scope(&self) -> FeedScope {
        FeedScope::new(self.provider.email_scope(&self.account), RAW_STATE_FEED)
    }
}

impl<P: Provider + 'static> Account for Bridged<P> {
    fn info(&self) -> AccountInfo {
        AccountInfo {
            account: self.account.clone(),
        }
    }

    fn mail_feed(&self) -> Option<&dyn MailFeed> {
        let mail = self.provider.connection_info().capabilities.mail();
        mail.then_some(self as &dyn MailFeed)
    }

    fn mail_writes(&self) -> Option<&dyn MailWrites> {
        let writes = self.provider.connection_info().capabilities.mail_writes();
        writes.then_some(self as &dyn MailWrites)
    }

    #[cfg(feature = "import")]
    fn importers(&self) -> Option<&dyn crate::import::MailImporter> {
        self.provider.mail_importer()
    }
}

impl<P: Provider + 'static> MailFeed for Bridged<P> {
    fn scopes(&self) -> Vec<FeedScope> {
        vec![self.scope()]
    }

    fn scope_for(&self, folder: &MailboxId) -> Option<FeedScope> {
        let scope = self.scope();
        let reaches = match scope.scope() {
            SyncScope::ImapMailbox { mailbox, .. }
            | SyncScope::GraphFolder {
                folder: mailbox, ..
            } => mailbox == folder,
            SyncScope::JmapType { data_type, .. } => *data_type == JmapDataType::Email,
            SyncScope::GmailMessages { .. } => true,
            // Not a scope of mail: a pass over it lists no folder.
            _ => false,
        };
        reaches.then_some(scope)
    }

    fn guarantee(&self) -> FeedGuarantee {
        FeedGuarantee::ProgressOnly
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
        let stream = self.provider.stream_email(
            &self.account,
            from.map(Checkpoint::state),
            window.clone(),
            tuning.fetch_batch,
            tuning.chunk_size,
        );
        FeedPass::new(Box::pin(bridge_stream(
            stream,
            scope.clone(),
            from.is_some(),
            window,
        )))
    }
}

/// The chunks of `stream` as feed items, ended by the outcome they prove.
fn bridge_stream(
    mut stream: crate::EmailStream<'_>,
    scope: FeedScope,
    from_cursor: bool,
    window: MailboxWindows,
) -> impl futures_core::Stream<Item = Result<FeedItem, PassFailure>> + Send + '_ {
    async_stream::stream! {
        let mut last: Option<Checkpoint> = None;
        let mut cut_short = false;
        let mut said = None;
        while let Some(chunk) = stream.next().await {
            let chunk = match chunk {
                Ok(chunk) => chunk,
                Err(error) => {
                    yield Err(PassFailure::Failed(error));
                    return;
                }
            };
            let kind = match chunk.mode {
                PassMode::Additive => SyncKind::Delta,
                PassMode::Reconcile => SyncKind::Snapshot,
            };
            let (listed_all, unproven) = (chunk.is_reconcile_final(), chunk.unproven());
            cut_short = chunk.is_cut_short();
            let not_given = chunk.not_given().iter().map(|one| one.key.clone()).collect();
            let changes = FeedChanges {
                changed: chunk.changed,
                patched: chunk.patched,
                removed: chunk.removed,
                present: chunk.present,
                unreadable: not_given,
                total: chunk.total,
            };
            // A chunk that only marks a checkpoint repeats the pass's total.
            if !changes.is_empty() || changes.total != said {
                said = changes.total;
                yield Ok(FeedItem::Changes(kind, changes));
            }
            if let Some(state) = chunk.advance_to {
                let at = Checkpoint::new(scope.clone(), state);
                if let Some(after) = unproven {
                    yield Ok(FeedItem::End(PassOutcome::Listed { at, after }));
                    return;
                }
                if listed_all {
                    yield Ok(FeedItem::End(PassOutcome::Complete {
                        to: at,
                        window: window.clone(),
                        fell_back: from_cursor,
                    }));
                    return;
                }
                yield Ok(FeedItem::Checkpoint(at.clone()));
                last = Some(at);
            }
        }
        // A bare end. Without a checkpoint there is nothing to claim, and the pass reads as
        // interrupted; with one, the bridge cannot tell a whole delta from a cut one.
        if let Some(at) = last {
            yield Ok(FeedItem::End(if cut_short {
                PassOutcome::CutShort { at }
            } else {
                PassOutcome::Progress { at }
            }));
        }
    }
}

#[async_trait]
impl<P: Provider + 'static> MailWrites for Bridged<P> {
    async fn edit(
        &self,
        edits: &[MailEdit],
        unless_changed_since: Option<&Checkpoint>,
    ) -> WriteEvidence<MailEditReceipt> {
        if unless_changed_since.is_some() {
            // `Provider::edit_mail` has nowhere to carry a guard.
            let error = ProviderError::permanent("this adapter cannot guard a write");
            return WriteEvidence::Unapplied(NotApplied::Unsupported, error);
        }
        let mut batch = BatchEvidence::new();
        for edit in edits {
            if batch.sends(edit.target()) {
                let result = self.provider.edit_mail(&self.account, edit).await;
                batch.settle(edit.target(), WriteEvidence::of_provider(result));
            }
        }
        batch.finish()
    }
}

#[cfg(test)]
#[path = "bridge_tests.rs"]
mod tests;
