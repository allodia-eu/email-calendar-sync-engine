//! One mailbox's mail: a span of it, newest first, and how far back the store holds it.
//!
//! Both walk `message_account_date` for the one account and answer the membership per row with a
//! primary-key probe on `membership`, so neither reads a payload or sorts. The span stops at
//! `limit` rows; the oldest stops at the first row filed in the mailbox, walking up from the
//! account's oldest mail.

use std::collections::BTreeMap;

use engine_core::{
    ids::{AccountId, MailboxId},
    mail::MailFlags,
    time::UtcDateTime,
};
use engine_store::{MailListRow, MailboxCounts, Result, StoreError};
use rusqlite::{Connection, types::Value};

use super::{COLUMNS, ORDER, order_key, ordering_index, placeholders, read_row, sql_limit};
use crate::{convert, sql};

/// The membership probe both reads share: the row is filed in the mailbox bound to `?{n}`.
fn filed_in(parameter: usize) -> String {
    format!(
        "EXISTS (SELECT 1 FROM membership b WHERE b.scope_key = m.scope_key \
         AND b.provider_key = m.provider_key AND b.kind = 'mailbox' AND b.value = ?{parameter})"
    )
}

/// The span read over `n` accounts: the accounts, then `since`, `until`, the mailbox and the
/// limit, in that parameter order.
pub(super) fn span_sql(n: usize) -> String {
    format!(
        "SELECT {COLUMNS} FROM message m {} WHERE m.account IN ({}) \
         AND m.date_utc >= ?{} AND m.date_utc < ?{} AND {} {ORDER} LIMIT ?{}",
        ordering_index(n),
        placeholders(n),
        n + 1,
        n + 2,
        filed_in(n + 3),
        n + 4
    )
}

/// The oldest read: the account, then the mailbox.
pub(super) fn oldest_sql() -> String {
    format!(
        "SELECT m.date_utc FROM message m INDEXED BY message_account_date \
         WHERE m.account = ?1 AND m.date_utc IS NOT NULL AND {} \
         ORDER BY m.date_utc ASC LIMIT 1",
        filed_in(2)
    )
}

/// The rows across `accounts` filed in `mailbox` and dated within `[since, until)`, newest first,
/// capped at `limit`.
///
/// # Errors
///
/// Returns [`StoreError::Backend`](engine_store::StoreError::Backend) on a backend failure or a
/// corrupt stored key, instant or id.
pub(crate) fn in_mailbox(
    conn: &Connection,
    accounts: &[AccountId],
    mailbox: &MailboxId,
    (since, until): (UtcDateTime, UtcDateTime),
    limit: usize,
) -> Result<Vec<MailListRow>> {
    let sql = span_sql(accounts.len());
    let mut params: Vec<Value> = accounts
        .iter()
        .map(|account| Value::Text(account.as_str().to_owned()))
        .collect();
    params.push(Value::Text(convert::instant_to_text(since)));
    params.push(Value::Text(convert::instant_to_text(until)));
    params.push(Value::Text(mailbox.as_str().to_owned()));
    params.push(Value::Integer(sql_limit(limit)));
    let raw = sql::query_all(conn, &sql, rusqlite::params_from_iter(params), read_row)?;
    raw.into_iter().map(MailListRow::try_from).collect()
}

/// The newest-first walk of one mailbox in one scope, which is `membership_mailbox_date` read
/// backwards: `value` and `scope_key` by equality, then the date and key in the order `ORDER`
/// names, so the plan has no sort and stops after `limit` rows. The scope is bound because a
/// mailbox id is the account's own, and `membership` knows scopes, not accounts.
///
/// The index is named for the reason [`ordering_index`] names its own: left to itself SQLite may
/// prefer `membership_lookup` and sort the whole folder.
pub(super) fn filed_in_sql() -> String {
    format!(
        "SELECT {COLUMNS} FROM membership d INDEXED BY membership_mailbox_date \
         JOIN message m ON m.scope_key = d.scope_key AND m.provider_key = d.provider_key \
         WHERE d.kind = 'mailbox' AND d.value = ?1 AND d.scope_key = ?2 \
         ORDER BY d.date_utc DESC, d.provider_key DESC LIMIT ?3"
    )
}

/// The newest `limit` rows filed in any of `pairs`, among `accounts`, newest first.
///
/// One walk per pair and per scope of the pair's account (an account has a handful, and the
/// scopes that file no mail seek to nothing), each cut at `limit`, then merged: the newest
/// `limit` of the union lie within each walk's newest `limit`. A message filed in several of the
/// named mailboxes is found by each walk and kept once.
///
/// # Errors
///
/// Returns [`StoreError::Backend`](engine_store::StoreError::Backend) on a backend failure or a
/// corrupt stored key, instant or id.
pub(crate) fn newest_filed_in(
    conn: &Connection,
    accounts: &[AccountId],
    pairs: &[(AccountId, MailboxId)],
    limit: usize,
) -> Result<Vec<MailListRow>> {
    let sql = filed_in_sql();
    let mut rows: Vec<MailListRow> = Vec::new();
    for (account, mailbox) in pairs.iter().filter(|(a, _)| accounts.contains(a)) {
        let scopes = sql::query_all(
            conn,
            "SELECT scope_key FROM sync_scope WHERE account = ?1",
            [account.as_str()],
            |row| row.get::<_, String>(0),
        )?;
        for scope in scopes {
            let raw = sql::query_all(
                conn,
                &sql,
                (mailbox.as_str(), scope.as_str(), sql_limit(limit)),
                read_row,
            )?;
            for row in raw {
                rows.push(MailListRow::try_from(row)?);
            }
        }
    }
    rows.sort_by(|a, b| order_key(b).cmp(&order_key(a)));
    rows.dedup_by(|a, b| a.account == b.account && a.mail.key == b.mail.key);
    rows.truncate(limit);
    Ok(rows)
}

/// The date of the oldest message `account` holds in `mailbox`, or `None` when it holds no
/// dated mail there.
///
/// # Errors
///
/// Returns [`StoreError::Backend`](engine_store::StoreError::Backend) on a backend failure or a
/// corrupt stored instant.
pub(crate) fn oldest_in_mailbox(
    conn: &Connection,
    account: &AccountId,
    mailbox: &MailboxId,
) -> Result<Option<UtcDateTime>> {
    let oldest = sql::query_opt(
        conn,
        &oldest_sql(),
        (account.as_str(), mailbox.as_str()),
        |row| row.get::<_, String>(0),
    )?;
    oldest.map(|text| convert::parse_instant(&text)).transpose()
}

/// The counting read: one row per `(mailbox, flags)` pair of `account`'s mail, so the statement
/// returns a handful of groups however many messages there are, and the unread rule stays
/// [`MailFlags::is_unread`] rather than a bit mask repeated in SQL.
const COUNTS_SQL: &str = "SELECT b.value, m.flags, count(*) FROM message m \
     JOIN membership b ON b.scope_key = m.scope_key AND b.provider_key = m.provider_key \
     AND b.kind = 'mailbox' \
     WHERE m.account = ?1 GROUP BY b.value, m.flags";

/// How many messages `account` holds in each mailbox and how many of them are unread.
///
/// # Errors
///
/// Returns [`StoreError::Backend`] on a backend failure or a corrupt stored id or count.
pub(crate) fn mailbox_counts(
    conn: &Connection,
    account: &AccountId,
) -> Result<BTreeMap<MailboxId, MailboxCounts>> {
    let groups = sql::query_all(conn, COUNTS_SQL, [account.as_str()], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, i64>(2)?,
        ))
    })?;
    let corrupt = |what: &str| StoreError::Backend(format!("a stored {what} is malformed"));
    let mut counts: BTreeMap<MailboxId, MailboxCounts> = BTreeMap::new();
    for (mailbox, flags, n) in groups {
        let mailbox = MailboxId::try_from(mailbox.as_str()).map_err(|_| corrupt("mailbox id"))?;
        let n = usize::try_from(n).map_err(|_| corrupt("count"))?;
        let flags = MailFlags::from_bits(u32::try_from(flags).unwrap_or_default());
        let entry = counts.entry(mailbox).or_default();
        entry.total += n;
        if flags.is_unread() {
            entry.unread += n;
        }
    }
    Ok(counts)
}
