//! Local depth narrowing: drop an account's mail that falls outside a narrowed
//! [`SyncWindow`], without a live provider.
//!
//! A sync under a narrower window drops nothing by itself, so this prune is how a host makes a
//! reduced depth hold. It removes what a first sync under that window would not have stored, and
//! the next sync goes on from the cursor it had (`store-and-sync.md`).
//!
//! It filters on the arrival the server gave, the date a provider window compares (IMAP `SINCE`,
//! JMAP `after` on `receivedAt`, Graph `receivedDateTime ge`). Comparison is on the UTC **date**
//! prefix against the window's inclusive floor date, so a message *on* the floor date is kept and
//! only strictly-earlier mail is dropped.
//!
//! A message the server gave **no arrival** for is kept, however long ago this device first
//! stored it. A sync admits it under every window, so one removed here would be stored anew by
//! the next pass that lists it, and arrive again as new mail. `message.date_utc` holds the
//! device's date for it and does not say whose it is; the payload, which holds only what the
//! server gave, does.
//!
//! A mailbox the host holds further back ([`MailboxWindows::deepen`]) keeps its older mail: a
//! message is kept when the window of any mailbox it is filed in admits it, the same rule a sync
//! admits it by, so a depth-reduction prune never deletes what a deeper pass fetched.
//!
//! **What the store claims to hold is lowered in the same transaction.** Each mail scope's cursor
//! is stored with the depth it covers ([`StampedCursor`]), which is what a widening starts from and
//! what a read of the store vouches for; left as it was, it would claim the mail removed here. The
//! provider's own cursor is kept, so a later delta sync goes on from it.
//!
//! Like [`forget_account`](crate::SqliteStore::forget_account) it is not lease-gated: the store's
//! single connection serializes it atomically against any in-flight sync. Each mail scope it
//! dropped mail from, or lowered, it takes from a pass that holds it, as
//! [`clear_scope_cursor`](crate::SqliteStore::clear_scope_cursor) does: that pass would write its
//! own depth back with its next commit. The record it leaves there is always another text than the
//! pass left ([`StampedCursor::restamped`]), which is how the pass knows to end and not to begin
//! again under its own window. A scope with nothing to drop or lower is left alone, and so is its
//! pass. It reuses the scope tombstone ([`scope_ops::tombstone`]), so the derived
//! search/thread/occurrence rows and the two lease-free content caches go with each object — the
//! caches being the bulk of what the mail occupied. The blob each source row named is
//! content-addressed and shared, so the files are reclaimed by
//! [`SqliteStore::sweep_unreferenced_blobs`] and the freed database pages by
//! [`SqliteStore::vacuum`], both of which a host runs after this.

use engine_core::{
    ids::AccountId,
    sync::{MailboxWindows, SearchDomain, StampedCursor, SyncScope, SyncState},
};
use engine_store::{Clock, PruneReport, Result};
use rusqlite::{Connection, Transaction};

use crate::{SqliteStore, arrival::SERVER_ARRIVAL, convert, mail_ops, scope_ops};

impl<C: Clock> SqliteStore<C> {
    /// Removes `account`'s locally-stored mail whose date falls **before** `window`'s
    /// floor, keeping in-window mail, mail the server gave no arrival for, non-mail objects,
    /// account metadata, and every other account. After the user narrows the window a host calls
    /// this, so that the new depth holds; it needs no provider.
    ///
    /// `window` is a plain [`SyncWindow`](engine_core::sync::SyncWindow) for the whole
    /// account, or [`MailboxWindows`] when some mailboxes are held further back: a message
    /// filed in one of those is kept while that mailbox's window admits it. Pass the same
    /// windows the account syncs under.
    ///
    /// An unbounded account window (`SyncWindow::full`) has no floor, so nothing is outside
    /// it and this is a no-op. Each removed message takes its derived search/thread/
    /// occurrence rows with it (the same tombstone a snapshot reconciliation applies);
    /// the lease-free cached body and raw-source blob are left to eviction/`vacuum`.
    ///
    /// The depth recorded with each mail scope is lowered to `window` with it, so the store claims
    /// no mail it dropped, and a later sync under a wider window fetches that mail again. The next
    /// sync under this one goes on from the cursor it had, and so does a widening that was under
    /// way, as far as `window` reaches. A mail sync running meanwhile is refused at its next commit
    /// ([`engine_store::StoreError::StaleLease`]), unless there was nothing to drop or to lower in
    /// its scope.
    ///
    /// # Errors
    ///
    /// Returns [`engine_store::StoreError::Backend`] on a backend failure.
    pub async fn prune_account_mail_outside_window(
        &self,
        account: &AccountId,
        window: impl Into<MailboxWindows>,
    ) -> Result<PruneReport> {
        let windows = window.into();
        if !windows.account().is_bounded() {
            return Ok(PruneReport::default());
        }
        let account = account.clone();
        self.call(move |conn| prune_account_mail(conn, &account, &windows))
            .await
    }
}

/// Tombstones every out-of-window mail object across the account's mail scopes in one
/// transaction, returning the count. Non-mail scopes are skipped, so calendar/contact
/// objects and account metadata are untouched.
fn prune_account_mail(
    conn: &mut Connection,
    account: &AccountId,
    windows: &MailboxWindows,
) -> Result<PruneReport> {
    let Some(floor) = windows.account().floor() else {
        return Ok(PruneReport::default());
    };
    // The stored `date_utc` is `YYYY-MM-DDT…Z`; compare its 10-char UTC date prefix
    // against the floor's canonical `YYYY-MM-DD`, so the check is date-granular and
    // immune to any sub-second component the timestamp might carry.
    let floor = floor.to_string();
    let tx = conn.transaction().map_err(convert::backend)?;
    let mut messages_removed = 0;
    for scope in scope_ops::account_scopes(&tx, account)? {
        if scope.search_domain() != Some(SearchDomain::Mail) {
            continue;
        }
        let scope_key = convert::scope_key(&scope);
        let mut removed = 0;
        for key in out_of_window_keys(&tx, &scope_key, &floor, windows)? {
            if scope_ops::tombstone(&tx, &scope_key, &key)? {
                removed += 1;
            }
        }
        narrow_depth(&tx, &scope, &scope_key, windows, removed > 0)?;
        messages_removed += removed;
    }
    tx.commit().map_err(convert::backend)?;
    Ok(PruneReport { messages_removed })
}

/// Lowers the depth recorded with `scope`'s cursor to `windows`, and takes the scope from a pass
/// that holds it. A scope of one folder records that folder's own window. Nothing is written where
/// the record says no more than that already and no mail was `dropped`.
fn narrow_depth(
    tx: &Transaction<'_>,
    scope: &SyncScope,
    scope_key: &str,
    windows: &MailboxWindows,
    dropped: bool,
) -> Result<()> {
    let folder = scope.folder();
    let own = folder.map(|folder| MailboxWindows::new(windows.window_for(folder)));
    let cursor: Option<String> = tx
        .query_row(
            "SELECT cursor FROM sync_scope WHERE scope_key = ?1",
            [scope_key],
            |row| row.get(0),
        )
        .map_err(convert::backend)?;
    let stored = cursor.map(SyncState::new);
    let mut narrowed = stored
        .clone()
        .map(|stored| StampedCursor::parse(stored).narrowed_to(own.as_ref().unwrap_or(windows)));
    if narrowed.as_ref().map(StampedCursor::to_state) == stored {
        if !dropped {
            return Ok(());
        }
        narrowed = narrowed.map(StampedCursor::restamped);
    }
    let narrowed = narrowed.map(|narrowed| narrowed.to_state());
    tx.execute(
        "UPDATE sync_scope SET cursor = ?2, token = token + 1, lease_expiry = NULL
          WHERE scope_key = ?1",
        (scope_key, narrowed.as_ref().map(SyncState::as_str)),
    )
    .map_err(convert::backend)?;
    Ok(())
}

/// The provider keys of a scope's mail dated strictly before the account's `floor` (a
/// `YYYY-MM-DD` UTC date) that no deeper mailbox window holds. A message whose payload carries no
/// arrival is excluded: its row's date is this device's, which no window is about. Collected
/// up front so the read statement is released before the tombstone deletes run against the
/// same transaction.
fn out_of_window_keys(
    tx: &Transaction<'_>,
    scope_key: &str,
    floor: &str,
    windows: &MailboxWindows,
) -> Result<Vec<String>> {
    let mut stmt = tx
        .prepare(&format!(
            "SELECT m.provider_key, m.date_utc,
                    (SELECT group_concat(b.value, char(10)) FROM membership b
                      WHERE b.scope_key = m.scope_key AND b.provider_key = m.provider_key
                        AND b.kind = 'mailbox')
               FROM message m
              WHERE m.scope_key = ?1 AND m.date_utc IS NOT NULL
                AND substr(m.date_utc, 1, 10) < ?2
                AND EXISTS (SELECT 1 FROM object o
                             WHERE o.scope_key = m.scope_key AND o.provider_key = m.provider_key
                               AND {SERVER_ARRIVAL} IS NOT NULL)",
        ))
        .map_err(convert::backend)?;
    let rows = stmt
        .query_map((scope_key, floor), |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })
        .map_err(convert::backend)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(convert::backend)?;
    let mut keys = Vec::new();
    for (key, date, mailboxes) in rows {
        let date = convert::parse_instant(&date)?;
        if !windows.admits(&mail_ops::mailboxes(mailboxes.as_deref()), Some(date)) {
            keys.push(key);
        }
    }
    Ok(keys)
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_depth;
