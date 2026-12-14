//! `MemStore`'s ordered, filtered mail listing: the reference answer of
//! [`StoreRead::list_mail_ordered`](crate::StoreRead::list_mail_ordered) and
//! [`StoreRead::count_mail`](crate::StoreRead::count_mail).
//!
//! It scans every scope of the accounts named and ranks in memory through
//! [`MailOrder::compare`]; what it pins is the answer, which a backend with indexes reaches by its
//! own route.

use engine_core::{
    ids::ProviderKey,
    search_index::{AddressField, MailRow},
    sync::SyncScope,
};

use super::{
    Inner, ScopeCell,
    read::{categories_of, keywords_of, mailboxes_of},
};
use crate::{
    list_order::{MailFilter, MailListScope, MailOrder, Ranked},
    read::MailListRow,
};

/// One stored message a listing selected.
struct Found<'a> {
    scope: &'a SyncScope,
    cell: &'a ScopeCell,
    key: &'a ProviderKey,
    mail: &'a MailRow,
}

impl Found<'_> {
    fn ranked(&self) -> Ranked<'_, SyncScope> {
        Ranked {
            row: self.mail,
            account: self.scope.account(),
            scope: self.scope,
        }
    }
}

/// The rows of `scope` that meet `filter`, ranked by `order` and capped at `limit`.
pub(super) fn list(
    inner: &Inner,
    scope: MailListScope<'_>,
    filter: Option<MailFilter<'_>>,
    order: MailOrder,
    limit: usize,
) -> Vec<MailListRow> {
    let mut found = select(inner, scope, filter);
    found.sort_by(|a, b| order.compare(a.ranked(), b.ranked()));
    found
        .into_iter()
        .take(limit)
        .map(|found| MailListRow {
            account: found.scope.account().clone(),
            mailboxes: mailboxes_of(found.cell, found.key),
            keywords: keywords_of(found.cell, found.key),
            categories: categories_of(found.cell, found.key),
            mail: found.mail.clone(),
        })
        .collect()
}

/// How many rows of `scope` meet `filter`.
pub(super) fn count(
    inner: &Inner,
    scope: MailListScope<'_>,
    filter: Option<MailFilter<'_>>,
) -> usize {
    select(inner, scope, filter).len()
}

fn select<'a>(
    inner: &'a Inner,
    scope: MailListScope<'_>,
    filter: Option<MailFilter<'_>>,
) -> Vec<Found<'a>> {
    let mut found = Vec::new();
    for (sync_scope, cell) in &inner.scopes {
        let account = sync_scope.account();
        let spanned = match scope {
            MailListScope::Accounts(accounts) => accounts.contains(account),
            MailListScope::FiledIn(pairs) => pairs.iter().any(|(owner, _)| owner == account),
        };
        if !spanned {
            continue;
        }
        // Mail rows are cleared on tombstone, so the stored ones are the scope's live mail.
        for (key, mail) in &cell.messages {
            if let MailListScope::FiledIn(pairs) = scope {
                let filed = mailboxes_of(cell, key);
                if !pairs
                    .iter()
                    .any(|(owner, mailbox)| owner == account && filed.contains(mailbox))
                {
                    continue;
                }
            }
            if let Some(filter) = filter {
                let recipients = cell
                    .addresses
                    .get(key)
                    .into_iter()
                    .flatten()
                    .filter(|row| matches!(row.field, AddressField::To | AddressField::Cc))
                    .map(|row| row.addr.as_str());
                if !filter.keeps(mail, recipients) {
                    continue;
                }
            }
            found.push(Found {
                scope: sync_scope,
                cell,
                key,
                mail,
            });
        }
    }
    found
}
