//! An account's labels on `Engine`: read from the store, and changed through the outbox.

use std::collections::BTreeSet;

use engine_core::{
    ids::AccountId,
    mail::{Label, LabelId, LabelSupport},
};
use engine_provider::{LabelChange, Provider};
use engine_store::StoreRead;
use engine_sync::{LabelEditOutcome, edit_label};

use super::{LEASE_TTL, map_sync_error, worker};
use crate::{ApiError, Engine};

impl Engine {
    /// One account's labels, from the store: the list the account gave at its last refresh, in
    /// its order, then the labels its stored messages carry that the list does not name, keywords
    /// before categories.
    ///
    /// A label in use and not listed (a keyword another client set, or a category the account's
    /// master list lacks) is named by its own text: [`Label::new`] with the keyword or the
    /// category name, and no colour. A category counts as listed when a listed one has the same
    /// name ignoring case, as Outlook matches them. Labels that are mailboxes (Gmail) come from
    /// the list alone, since a message's mailbox memberships do not say which of them are labels.
    ///
    /// The labels in use include a keyword a host registered (`KeywordName`) when messages carry
    /// it: Gmail and Graph keep such a keyword as a hidden label or category but report it as
    /// the keyword, not as a label, so a host leaves its own keywords out of what it shows.
    ///
    /// Reads the store only, so it answers offline and at once; a sync pass or a label change
    /// refreshes the list. An account that keeps no list has only the labels in use.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Store`] on a backend failure.
    pub async fn labels(&self, account: &AccountId) -> Result<Vec<Label>, ApiError> {
        let mut labels = self.store.account_labels(account).await?;
        let listed: BTreeSet<LabelId> = labels.iter().map(|label| label.id.clone()).collect();
        let unlisted = self
            .store
            .labels_in_use(account)
            .await?
            .into_iter()
            .filter(|id| !listed.contains(id))
            .filter(|id| !same_category_listed(id, &labels));
        let mut seen_categories: Vec<String> = Vec::new();
        let extra: Vec<Label> = unlisted
            .filter(|id| match id {
                // One label per category name, whatever its capitalisation on the messages.
                LabelId::Category(category) => {
                    let new = !seen_categories.iter().any(|seen| category.same_name(seen));
                    if new {
                        seen_categories.push(category.as_str().to_owned());
                    }
                    new
                }
                _ => true,
            })
            .map(|id| {
                let name = match &id {
                    LabelId::Keyword(keyword) => keyword.as_str().to_owned(),
                    LabelId::Category(category) => category.as_str().to_owned(),
                    LabelId::Mailbox(mailbox) => mailbox.as_str().to_owned(),
                };
                Label::new(id, name)
            })
            .collect();
        labels.extend(extra);
        Ok(labels)
    }

    /// What `account` lets a host do with its labels: the axis they live on, whether it lists
    /// them, how a rename and a colour work. `None` where the provider keeps no labels.
    ///
    /// Read it before offering to create, rename, recolour or delete one.
    #[must_use]
    pub fn label_support<P: Provider>(
        &self,
        provider: &P,
        account: &AccountId,
    ) -> Option<LabelSupport> {
        provider
            .mail_labels()
            .map(|labels| labels.label_support(account))
    }

    /// Changes one account's list of labels through the durable outbox. On success the stored
    /// list is read again, and a renamed or deleted keyword or category is rewritten on the
    /// stored messages, so [`labels`](Self::labels) shows the result at once
    /// ([`LabelEditOutcome::labels_refreshed`] says whether that worked; if not, the next sync
    /// does it). A Gmail label (a mailbox) is left to the next sync on the messages.
    ///
    /// A create or rename onto a name another label already has, ignoring case, is refused as a
    /// conflict before anything is queued, on an account that lists its labels.
    ///
    /// A change the account cannot hold ([`LabelSupport`]: another axis, a blank or too long
    /// name, a colour outside its palette) is refused before anything is queued. A retryable
    /// failure leaves the change queued for [`drain_outbox`](Self::drain_outbox), which refreshes
    /// the list when it lands the change. Renaming a Microsoft category re-tags every message
    /// carrying it, and its label is then a new one
    /// ([`LabelEditOutcome::label`](engine_sync::LabelEditOutcome)).
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Sync`] if the provider keeps no labels, the change is refused or it
    /// fails; a retryable failure leaves it queued, a conflict settles it. An error that
    /// [`is_queued`](ApiError::is_queued) is no failure: an older change of the labels goes first,
    /// and the next drain makes this one.
    pub async fn edit_label<P: Provider>(
        &self,
        provider: &P,
        account: &AccountId,
        idempotency: &str,
        change: &LabelChange,
    ) -> Result<LabelEditOutcome, ApiError> {
        edit_label(
            provider,
            &self.store,
            account,
            worker(),
            LEASE_TTL,
            idempotency,
            change,
        )
        .await
        .map_err(map_sync_error)
    }
}

/// Whether `id` is a category the list already holds under another capitalisation.
fn same_category_listed(id: &LabelId, listed: &[Label]) -> bool {
    let LabelId::Category(category) = id else {
        return false;
    };
    listed.iter().any(|label| match &label.id {
        LabelId::Category(other) => category.same_name(other.as_str()),
        _ => false,
    })
}
