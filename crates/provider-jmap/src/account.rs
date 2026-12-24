//! The JMAP adapter as an [`Account`]: its mail as a feed (`crate::feed`), lists the server pages
//! (`crate::account_queries`), and writes that report evidence (`crate::account_writes`).

use std::sync::Arc;

use engine_core::{
    ids::{AccountId, MailboxId},
    sync::MailboxWindows,
};
use engine_provider::{
    Account, AccountInfo, Checkpoint, FeedGuarantee, FeedPass, FeedScope, FeedTuning, MailFeed,
    MailQueries, MailWrites, refuse_mismatch,
};

use crate::{JmapProvider, feed};

/// A JMAP account: one [`JmapProvider`], serving one account of the host.
///
/// Its feed's cursors are those `Provider::stream_email` stores, in both directions, so a host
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
        feed::scope(&self.provider, &self.account)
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
        engine_provider::Provider::mail_importer(self.provider.as_ref())
    }
}

impl MailFeed for JmapAccount {
    fn scopes(&self) -> Vec<FeedScope> {
        vec![self.scope()]
    }

    fn scope_for(&self, _folder: &MailboxId) -> Option<FeedScope> {
        Some(self.scope())
    }

    fn guarantee(&self) -> FeedGuarantee {
        feed::GUARANTEE
    }

    fn pass<'a>(
        &'a self,
        scope: &'a FeedScope,
        from: Option<&'a Checkpoint>,
        window: MailboxWindows,
        tuning: FeedTuning,
    ) -> FeedPass<'a> {
        refuse_mismatch(self, scope, from)
            .unwrap_or_else(|| feed::pass(&self.provider, scope, from, window, tuning))
    }
}

#[cfg(test)]
#[path = "account_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "account_unreadable_tests.rs"]
mod unreadable_tests;
