//! `MemStore`'s mail list: the reference answer of
//! [`StoreRead::list_mail`](crate::StoreRead::list_mail), as a function of the locked state so that
//! a read made of several of them sees one state.

use std::{cmp::Reverse, collections::BTreeSet};

use engine_core::{
    ids::{AccountId, ProviderKey, ThreadId},
    search_index::MailRow,
    sync::SyncScope,
};

use super::{
    Inner, ScopeCell,
    read::{categories_of, keywords_of, mailboxes_of},
};
use crate::read::{MailListRow, MailSelector};

/// The rows of [`StoreRead::list_mail`](crate::StoreRead::list_mail), out of the locked state.
pub(super) fn list_mail(
    inner: &Inner,
    accounts: &[AccountId],
    select: MailSelector<'_>,
    limit: usize,
) -> Vec<MailListRow> {
    let wanted: BTreeSet<&AccountId> = accounts.iter().collect();
    // The reference store has no index to seek into, so it scans every scope of every named
    // account and orders in memory. What it pins is the *answer*; a backend that stores an
    // ordered index on the date column reads only the rows it returns.
    let mut rows: Vec<(&SyncScope, MailListRow)> = Vec::new();
    for (scope, cell) in &inner.scopes {
        if !wanted.contains(scope.account()) {
            continue;
        }
        // Mail rows are cleared on tombstone (`remove_derived`), so the stored ones are
        // exactly the scope's live mail objects — no separate liveness join needed.
        for (key, mail) in &cell.messages {
            if !selects(select, scope.account(), cell, key, mail) {
                continue;
            }
            rows.push((
                scope,
                MailListRow {
                    account: scope.account().clone(),
                    mailboxes: mailboxes_of(cell, key),
                    keywords: keywords_of(cell, key),
                    categories: categories_of(cell, key),
                    mail: mail.clone(),
                },
            ));
        }
    }
    // Newest first, undated last, ties broken on the row's own identity, descending like the
    // SQLite store's `ORDER` (`date_utc, account, scope_key, provider_key`), so the sequence —
    // and so the window `limit` cuts — is the same on every read of an unchanged store.
    rows.sort_by(|(sa, a), (sb, b)| {
        Reverse((a.mail.date_utc, &a.account, sa, &a.mail.key)).cmp(&Reverse((
            b.mail.date_utc,
            &b.account,
            sb,
            &b.mail.key,
        )))
    });
    let mut rows: Vec<MailListRow> = rows.into_iter().map(|(_, row)| row).collect();
    if let MailSelector::FiledIn(_, after) = select {
        rows.retain(|row| after.is_none_or(|after| row.place() < *after));
        rows.sort_by_key(|row| Reverse(row.place()));
        rows.dedup_by_key(|row| row.place());
    }
    rows.truncate(limit);
    rows
}

/// Whether one stored row is named by `select`. An empty `Threads`/`Keys` slice names nothing,
/// which is what makes "complete these conversations" with no conversations a no-op.
fn selects(
    select: MailSelector<'_>,
    account: &AccountId,
    cell: &ScopeCell,
    key: &ProviderKey,
    mail: &MailRow,
) -> bool {
    match select {
        MailSelector::Newest => true,
        MailSelector::Threads(threads) => mail
            .thread_id
            .as_ref()
            .is_some_and(|id: &ThreadId| threads.contains(id)),
        MailSelector::Keys(keys) => keys.contains(key),
        MailSelector::Mailbox {
            mailbox,
            since,
            until,
        } => {
            mail.date_utc
                .is_some_and(|date| since <= date && date < until)
                && mailboxes_of(cell, key).contains(mailbox)
        }
        MailSelector::FiledIn(pairs, _) => mailboxes_of(cell, key)
            .iter()
            .any(|mailbox| pairs.iter().any(|(a, m)| a == account && m == mailbox)),
    }
}
