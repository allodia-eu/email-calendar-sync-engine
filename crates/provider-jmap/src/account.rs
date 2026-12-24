//! The JMAP adapter as an [`Account`]: a feed that ends every pass explicitly, lists the server
//! pages (`crate::account_queries`), and writes that report evidence (`crate::account_writes`).
//!
//! The feed says what [`Provider::stream_email`] cannot, because it sees the protocol: where a
//! delta ends, and a `cannotCalculateChanges` past the first page, which is a delta cut short.
//! Each delta page's `newState` is a valid point to resume from (RFC 8620 §5.2), so every page is
//! checkpointed.

use std::sync::Arc;

use engine_core::{
    error::FailureClass,
    ids::{AccountId, MailboxId},
    sync::{MailboxWindows, SyncState},
};
use engine_provider::{
    Account, AccountInfo, Checkpoint, FeedChanges, FeedGuarantee, FeedItem, FeedPass, FeedScope,
    FeedTuning, MailFeed, MailQueries, MailWrites, PassFailure, PassOutcome, Provider,
    RAW_STATE_FEED, SyncKind, refuse_mismatch,
};
use serde_json::json;

use crate::{
    JmapProvider,
    email_band::{carried, split},
    email_window::email_filter,
    error::JmapError,
    fetch::{MemberFetch, MemberPass, UpdatedAsState, delta_page},
    mail::{EMAIL_STATE_PROPERTIES, email_properties},
    readable::{read, readable_message, readable_state},
    request::capability,
    sync_ops::clamp_limit,
};

/// A JMAP account: one [`JmapProvider`], serving one account of the host.
///
/// Its feed's cursors are those [`Provider::stream_email`] stores, in both directions, so a host
/// changes from one to the other without a new sync.
#[derive(Debug, Clone)]
pub struct JmapAccount {
    pub(crate) provider: Arc<JmapProvider>,
    account: AccountId,
}

impl JmapAccount {
    /// `provider`, serving the host's `account`.
    #[must_use]
    pub fn new(provider: impl Into<Arc<JmapProvider>>, account: AccountId) -> Self {
        Self {
            provider: provider.into(),
            account,
        }
    }

    /// The one scope of its mail: the account's `Email` state.
    pub(crate) fn scope(&self) -> FeedScope {
        FeedScope::new(self.provider.email_scope(&self.account), RAW_STATE_FEED)
    }

    fn has_mail(&self) -> bool {
        self.provider.mail_account().is_ok()
    }
}

impl Account for JmapAccount {
    fn info(&self) -> AccountInfo {
        AccountInfo {
            account: self.account.clone(),
        }
    }

    fn mail_feed(&self) -> Option<&dyn MailFeed> {
        self.has_mail().then_some(self as &dyn MailFeed)
    }

    fn mail_queries(&self) -> Option<&dyn MailQueries> {
        self.has_mail().then_some(self as &dyn MailQueries)
    }

    fn mail_writes(&self) -> Option<&dyn MailWrites> {
        let writes = self.provider.capabilities.mail_writes();
        writes.then_some(self as &dyn MailWrites)
    }

    #[cfg(feature = "import")]
    fn importers(&self) -> Option<&dyn engine_provider::import::MailImporter> {
        self.provider.mail_importer()
    }
}

impl MailFeed for JmapAccount {
    fn scopes(&self) -> Vec<FeedScope> {
        vec![self.scope()]
    }

    // `Email/changes` covers the account, so its one scope lists every folder's mail.
    fn scope_for(&self, _folder: &MailboxId) -> Option<FeedScope> {
        Some(self.scope())
    }

    fn guarantee(&self) -> FeedGuarantee {
        FeedGuarantee::EndsExplicitly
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
        let provider = &self.provider;
        let at = |state: SyncState| Checkpoint::new(scope.clone(), state);
        FeedPass::new(Box::pin(async_stream::try_stream! {
            let account = provider.mail_account().map_err(failed)?;
            let fetch = MemberFetch {
                executor: provider.executor.as_ref(),
                account: &account,
                using: &[capability::CORE, capability::MAIL],
                type_name: "Email",
                properties: Some(email_properties(provider.message_detail)),
            };
            let updated = UpdatedAsState {
                properties: EMAIL_STATE_PROPERTIES,
                normalize: readable_state,
            };
            if let Some(baseline) = from {
                let limit = clamp_limit(
                    tuning.fetch_batch,
                    fetch.executor.session().limits().max_objects_in_get,
                );
                // A band in progress rides beside the `Email` state. A delta tombstones nothing,
                // so the band continues after it; a snapshot drops it.
                let (mut since, band) = split(baseline.state());
                let (mut first, mut walking_on) = (true, false);
                loop {
                    let page = match delta_page(&fetch, &since, limit, readable_message, &updated)
                        .await
                    {
                        Err(e) if e.failure_class() == FailureClass::NeedsResync => {
                            if first {
                                break;
                            }
                            // Everything up to `since` was handed on.
                            let at = at(carried(since, band.as_ref()));
                            yield FeedItem::End(PassOutcome::CutShort { at });
                            return;
                        }
                        page => page.map_err(failed)?,
                    };
                    first = false;
                    let mut unreadable = Vec::new();
                    let changes = FeedChanges {
                        changed: read(page.changed, &mut unreadable),
                        patched: read(page.patched, &mut unreadable),
                        removed: page.removed,
                        present: Vec::new(),
                        unreadable,
                        total: None,
                    };
                    for item in items(SyncKind::Delta, changes, tuning.chunk_size) {
                        yield item;
                    }
                    since = page.new_state;
                    let reached = at(carried(since.clone(), band.as_ref()));
                    yield FeedItem::Checkpoint(reached.clone());
                    if page.has_more {
                        continue;
                    }
                    // This walk's end may have been fixed before the pass began, by a pass it
                    // resumes. A second walk begins inside the pass, so wherever it ends it
                    // holds everything from before the pass.
                    if page.behind && !walking_on {
                        walking_on = true;
                        continue;
                    }
                    let from = baseline.clone();
                    yield FeedItem::End(PassOutcome::Exhausted { from, to: reached });
                    return;
                }
            }
            // A snapshot cannot be resumed, so it has no checkpoint until it is complete.
            let sort = json!([{ "property": "receivedAt", "isAscending": false }]);
            let filter = email_filter(&window);
            let mut pass = MemberPass::new(&fetch, sort, filter, tuning.fetch_batch, None);
            loop {
                let page = pass.next(readable_message, &updated).await.map_err(failed)?;
                let mut unreadable = Vec::new();
                let changes = FeedChanges {
                    changed: read(page.changed, &mut unreadable),
                    present: page.present,
                    unreadable,
                    total: page.total,
                    ..FeedChanges::default()
                };
                for item in items(SyncKind::Snapshot, changes, tuning.chunk_size) {
                    yield item;
                }
                if let Some(cursor) = page.next_cursor {
                    yield FeedItem::End(PassOutcome::Complete {
                        to: at(cursor),
                        window: window.clone(),
                        fell_back: from.is_some(),
                    });
                    return;
                }
            }
        }))
    }
}

/// `changes` as feed items of at most `size` messages; none when nothing changed.
fn items(kind: SyncKind, changes: FeedChanges, size: usize) -> Vec<FeedItem> {
    if changes == FeedChanges::default() {
        return Vec::new();
    }
    let items = changes.split(size).into_iter();
    items.map(|item| FeedItem::Changes(kind, item)).collect()
}

fn failed(error: JmapError) -> PassFailure {
    PassFailure::Failed(error.into())
}

#[cfg(test)]
#[path = "account_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "account_unreadable_tests.rs"]
mod unreadable_tests;
