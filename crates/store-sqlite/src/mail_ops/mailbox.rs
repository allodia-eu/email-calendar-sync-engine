//! One mailbox's mail: a span of it, newest first, and how far back the store holds it.
//!
//! Both walk `message_account_date` for the one account and answer the membership per row with a
//! primary-key probe on `membership`, so neither reads a payload or sorts. The span stops at
//! `limit` rows; the oldest stops at the first row filed in the mailbox, walking up from the
//! account's oldest mail.

use std::{cmp::Ordering, collections::BTreeMap};

use engine_core::{
    ids::{AccountId, MailboxId},
    mail::MailFlags,
    time::UtcDateTime,
};
use engine_store::{MailListRow, MailPlace, MailboxCounts, Result, StoreError};
use rusqlite::{Connection, Row, types::Value};

use super::{COLUMNS, ORDER, ordering_index, placeholders, read_row, sql_limit};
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

/// The key-only walk of one mailbox's dated mail in one scope, from below a bound on: a range of
/// `membership_mailbox_date` read backwards, a covering index search with `value` and `scope_key`
/// by equality and the date and key in the list's order, so the plan has no sort and stops after
/// `limit` rows, however far down the bound is. The scope is bound because a mailbox id is the
/// account's own, and `membership` knows scopes, not accounts.
///
/// The index is named for the reason [`ordering_index`] names its own: left to itself SQLite may
/// prefer `membership_lookup` and sort the whole folder.
pub(super) const DATED_SQL: &str = "SELECT d.date_utc, d.provider_key FROM membership d \
     INDEXED BY membership_mailbox_date \
     WHERE d.kind = 'mailbox' AND d.value = ?1 AND d.scope_key = ?2 \
     AND (d.date_utc, d.provider_key) < (?4, ?5) \
     ORDER BY d.date_utc DESC, d.provider_key DESC LIMIT ?3";

/// The walk of the undated mail, which ends the list: a range of its own, as a comparison with
/// `NULL` selects nothing.
pub(super) const UNDATED_SQL: &str = "SELECT d.date_utc, d.provider_key FROM membership d \
     INDEXED BY membership_mailbox_date \
     WHERE d.kind = 'mailbox' AND d.value = ?1 AND d.scope_key = ?2 \
     AND d.date_utc IS NULL AND d.provider_key < ?4 \
     ORDER BY d.provider_key DESC LIMIT ?3";

/// Above every text: SQLite sorts a blob after any of them.
const ABOVE_ALL: Value = Value::Blob(Vec::new());

/// The date (`None` among the undated) and key that `account`'s rows after `place` are below. The
/// account breaks a tie on the date before the key does.
fn bound(place: Option<&MailPlace>, account: &AccountId) -> (Option<Value>, Value) {
    let Some(place) = place else {
        return (Some(ABOVE_ALL), ABOVE_ALL);
    };
    let date = place
        .date
        .map(|date| Value::Text(convert::instant_to_text(date)));
    let key = match account.cmp(&place.account) {
        Ordering::Less => ABOVE_ALL,
        Ordering::Equal => Value::Text(place.key.as_str().to_owned()),
        Ordering::Greater => Value::Text(String::new()),
    };
    (date, key)
}

/// The dates and keys of the first `limit` messages of `mailbox` in `scope` below `bound`.
fn walk(
    conn: &Connection,
    (mailbox, scope): (&str, &str),
    (date, key): (Option<Value>, Value),
    limit: usize,
) -> Result<Vec<(Option<String>, String)>> {
    let read = |row: &Row<'_>| Ok((row.get(0)?, row.get(1)?));
    let (mut found, undated_from) = match date {
        Some(date) => {
            let params = (mailbox, scope, sql_limit(limit), date, key);
            (sql::query_all(conn, DATED_SQL, params, read)?, ABOVE_ALL)
        }
        None => (Vec::new(), key),
    };
    if found.len() < limit {
        let params = (mailbox, scope, sql_limit(limit - found.len()), undated_from);
        found.extend(sql::query_all(conn, UNDATED_SQL, params, read)?);
    }
    Ok(found)
}

/// The projection of one candidate, by the message's primary key.
pub(super) fn one_row_sql() -> String {
    format!("SELECT {COLUMNS} FROM message m WHERE m.scope_key = ?1 AND m.provider_key = ?2")
}

/// One message a walk found: what the list ranks it by ([`MailPlace`], then the scope), in the
/// order of its fields so the derived `Ord` is that ranking read ascending (`None`, an undated
/// message, sorts lowest).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Candidate {
    date: Option<String>,
    account: String,
    key: String,
    scope: String,
}

/// The newest `limit` rows filed in any of `pairs`, among `accounts`, newest first: those after
/// the place `after`, or from the top.
///
/// Two steps, so the projection (with its correlated membership sub-selects) is paid for the
/// rows returned and not for every walk's `limit`. First one key-only walk per pair and per scope
/// of the pair's account ([`walk`]; an account has a handful, looked up once, and scopes that
/// file no mail seek to nothing), each cut at `limit`; they are merged in the order
/// `(date, account, key, scope)` descending, de-duplicated on `(date, account, key)`, their
/// [`MailPlace`] (a message filed in several named mailboxes is found by each walk, and one held in
/// two scopes of an account by the walk of each), and cut at `limit`. Then the survivors are
/// projected by primary key.
///
/// # Errors
///
/// Returns [`StoreError::Backend`](engine_store::StoreError::Backend) on a backend failure or a
/// corrupt stored key, instant or id.
pub(crate) fn newest_filed_in(
    conn: &Connection,
    accounts: &[AccountId],
    pairs: &[(AccountId, MailboxId)],
    after: Option<&MailPlace>,
    limit: usize,
) -> Result<Vec<MailListRow>> {
    let mut scopes: BTreeMap<&AccountId, Vec<String>> = BTreeMap::new();
    let mut found: Vec<Candidate> = Vec::new();
    for (account, mailbox) in pairs.iter().filter(|(a, _)| accounts.contains(a)) {
        let held = match scopes.entry(account) {
            std::collections::btree_map::Entry::Occupied(held) => held.into_mut(),
            std::collections::btree_map::Entry::Vacant(slot) => slot.insert(sql::query_all(
                conn,
                "SELECT scope_key FROM sync_scope WHERE account = ?1",
                [account.as_str()],
                |row| row.get::<_, String>(0),
            )?),
        };
        for scope in held.iter() {
            let folder = (mailbox.as_str(), scope.as_str());
            let walked = walk(conn, folder, bound(after, account), limit)?;
            found.extend(walked.into_iter().map(|(date, key)| Candidate {
                date,
                account: account.as_str().to_owned(),
                scope: scope.clone(),
                key,
            }));
        }
    }
    found.sort_by(|a, b| b.cmp(a));
    found.dedup_by(|a, b| (&a.date, &a.account, &a.key) == (&b.date, &b.account, &b.key));
    found.truncate(limit);
    let sql = one_row_sql();
    let mut rows = Vec::with_capacity(found.len());
    for candidate in &found {
        let raw = sql::query_all(
            conn,
            &sql,
            (candidate.scope.as_str(), candidate.key.as_str()),
            read_row,
        )?;
        for row in raw {
            rows.push(MailListRow::try_from(row)?);
        }
    }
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
        tally(counts.entry(mailbox).or_default(), flags, n);
    }
    Ok(counts)
}

/// Adds `n` messages carrying the stored `flags` to `entry`; the unread rule is
/// [`MailFlags::is_unread`], whichever read counted them.
fn tally(entry: &mut MailboxCounts, flags: i64, n: usize) {
    entry.total += n;
    if MailFlags::from_bits(u32::try_from(flags).unwrap_or_default()).is_unread() {
        entry.unread += n;
    }
}

/// The counting read of one mailbox in one scope: the key-only index seek of [`DATED_SQL`] (value
/// and scope by equality, no date bound), each hit joined to its message by primary key for the
/// `flags` alone, grouped so the statement returns a handful of rows. The cost is the mailbox's
/// size, not the account's.
pub(super) const COUNTS_OF_SQL: &str = "SELECT m.flags, count(*) FROM membership d \
     INDEXED BY membership_mailbox_date \
     JOIN message m ON m.scope_key = d.scope_key AND m.provider_key = d.provider_key \
     WHERE d.kind = 'mailbox' AND d.value = ?1 AND d.scope_key = ?2 GROUP BY m.flags";

/// How many messages `account` holds in `mailbox` and how many of them are unread; zero for a
/// mailbox that holds nothing. One seek per scope of the account (a handful), as
/// [`newest_filed_in`] walks, so a message is counted once per scope that files it, as
/// [`mailbox_counts`] counts it.
///
/// # Errors
///
/// Returns [`StoreError::Backend`] on a backend failure or a corrupt stored count.
pub(crate) fn mailbox_counts_of(
    conn: &Connection,
    account: &AccountId,
    mailbox: &MailboxId,
) -> Result<MailboxCounts> {
    let scopes = sql::query_all(
        conn,
        "SELECT scope_key FROM sync_scope WHERE account = ?1",
        [account.as_str()],
        |row| row.get::<_, String>(0),
    )?;
    let mut counts = MailboxCounts::default();
    for scope in &scopes {
        let groups = sql::query_all(
            conn,
            COUNTS_OF_SQL,
            (mailbox.as_str(), scope.as_str()),
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        )?;
        for (flags, n) in groups {
            let n = usize::try_from(n)
                .map_err(|_| StoreError::Backend("a stored count is malformed".to_owned()))?;
            tally(&mut counts, flags, n);
        }
    }
    Ok(counts)
}
