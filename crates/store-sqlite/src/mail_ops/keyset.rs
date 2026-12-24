//! One mailbox's list from a place in it on ([`MailAfter`](engine_store::MailAfter)).
//!
//! A page is a range of `membership_mailbox_date`, sought by the place it starts after, so the
//! hundredth costs what the first does. The dated mail and the undated are two ranges: a row
//! value compared with `NULL` in it is no range.

use engine_core::{
    ids::AccountId,
    mail::{ListStart, MailPosition},
    sync::{ObjectKind, SyncScope, SyncState},
    time::UtcDateTime,
};
use engine_store::{HeldDepth, HeldMail, MailListRow, MailPlace, Result};
use rusqlite::{Connection, types::Value};

use super::{mailbox::one_row_sql, read_row, sql_limit};
use crate::{
    convert::{self, backend},
    sql,
};

/// The dated mail of a mailbox in one scope: the mailbox and the scope, the oldest date held
/// (`''` for no floor: every date sorts after it, and `NULL` compares as neither), the limit, and
/// where the read starts below the top, the date and the key it starts after, or the date it starts
/// before.
pub(super) fn dated_sql(start: &ListStart) -> String {
    let place = match start {
        ListStart::Top => "",
        ListStart::After(_) => "AND (d.date_utc, d.provider_key) < (?5, ?6) ",
        ListStart::Before(_) => "AND d.date_utc < ?5 ",
    };
    format!(
        "SELECT d.date_utc, d.provider_key FROM membership d \
         INDEXED BY membership_mailbox_date \
         WHERE d.kind = 'mailbox' AND d.value = ?1 AND d.scope_key = ?2 AND d.date_utc >= ?3 \
         {place}ORDER BY d.date_utc DESC, d.provider_key DESC LIMIT ?4"
    )
}

/// The undated mail of a mailbox in one scope, at the end of its list: the mailbox, the scope and
/// the limit, and where the read starts `after` a place, its key.
pub(super) fn undated_sql(after: bool) -> String {
    let place = if after {
        "AND d.provider_key < ?4 "
    } else {
        ""
    };
    format!(
        "SELECT d.date_utc, d.provider_key FROM membership d \
         INDEXED BY membership_mailbox_date \
         WHERE d.kind = 'mailbox' AND d.value = ?1 AND d.scope_key = ?2 AND d.date_utc IS NULL \
         {place}ORDER BY d.provider_key DESC LIMIT ?3"
    )
}

/// A message found: its place in the list as stored, and its scope. The derived `Ord` is the
/// list's order read backwards, `None` lowest.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Found {
    date: Option<String>,
    key: String,
    scope: String,
}

/// Up to `limit` rows after each of `places`, in the list's order, with how much of its mailbox
/// the store can speak for. All of it is one view of the database.
///
/// # Errors
///
/// Returns [`StoreError::Backend`](engine_store::StoreError::Backend) on a backend failure or a
/// corrupt stored value.
pub(crate) fn mail_after(
    conn: &Connection,
    places: &[MailPlace],
    limit: usize,
) -> Result<Vec<HeldMail>> {
    let view = conn.unchecked_transaction().map_err(backend)?;
    places
        .iter()
        .map(|place| one_mailbox(&view, place, limit))
        .collect()
}

fn one_mailbox(view: &Connection, place: &MailPlace, limit: usize) -> Result<HeldMail> {
    let MailPlace {
        account,
        mailbox,
        start,
    } = place;
    let mut depth: Option<HeldDepth> = None;
    let mut scopes = Vec::new();
    let mut lists = Vec::new();
    for (key, cursor) in recorded_scopes(view, account)? {
        let scope: SyncScope = serde_json::from_str(&key).map_err(backend)?;
        if scope.object_kind() == Some(ObjectKind::Mailbox) {
            lists.push(key);
        } else if let Some(own) = HeldDepth::of(&scope, Some(&SyncState::new(cursor)), mailbox) {
            depth = Some(depth.map_or(own, |held| held.and(own)));
            scopes.push(key);
        }
    }
    if !lists.is_empty() && !is_known(view, account, mailbox.as_str(), &lists)? {
        return Ok(HeldMail::NoSuchMailbox);
    }
    let Some(depth) = depth else {
        return Ok(HeldMail::NotHeld);
    };

    let mut found = Vec::new();
    for scope in scopes {
        // One more than asked for, which says whether there are more.
        walk(
            view,
            (mailbox.as_str(), &scope),
            depth.since,
            start,
            limit.saturating_add(1),
            &mut found,
        )?;
    }
    found.sort_by(|a, b| b.cmp(a));
    found.dedup_by(|a, b| (&a.date, &a.key) == (&b.date, &b.key));
    let more = found.len() > limit;
    found.truncate(limit);

    let sql = one_row_sql();
    let mut rows = Vec::with_capacity(found.len());
    for Found { key, scope, .. } in found {
        for row in sql::query_all(view, &sql, (scope, key), read_row)? {
            rows.push(MailListRow::try_from(row)?);
        }
    }
    Ok(HeldMail::Held {
        rows,
        more,
        since: depth.since,
    })
}

/// The scopes of `account` a pass has recorded a cursor for, with it.
fn recorded_scopes(conn: &Connection, account: &AccountId) -> Result<Vec<(String, String)>> {
    sql::query_all(
        conn,
        "SELECT scope_key, cursor FROM sync_scope WHERE account = ?1 AND cursor IS NOT NULL",
        [account.as_str()],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
}

/// Whether `account` has `mailbox`: one of its `lists` of mailboxes names it, or a message is filed
/// in it.
fn is_known(
    conn: &Connection,
    account: &AccountId,
    mailbox: &str,
    lists: &[String],
) -> Result<bool> {
    for list in lists {
        let named = "SELECT 1 FROM object WHERE scope_key = ?1 AND provider_key = ?2";
        if !sql::query_all(conn, named, (list, mailbox), |_| Ok(()))?.is_empty() {
            return Ok(true);
        }
    }
    let filed = "SELECT 1 FROM sync_scope s WHERE s.account = ?1 AND EXISTS (
                     SELECT 1 FROM membership m INDEXED BY membership_mailbox_date
                      WHERE m.kind = 'mailbox' AND m.value = ?2 AND m.scope_key = s.scope_key)
                 LIMIT 1";
    Ok(!sql::query_all(conn, filed, (account.as_str(), mailbox), |_| Ok(()))?.is_empty())
}

/// The first `limit` messages of a mailbox in one scope from `start` on: dated ones back to
/// `since`, then, where the whole mailbox is held, undated ones.
fn walk(
    conn: &Connection,
    (mailbox, scope): (&str, &str),
    since: Option<UtcDateTime>,
    start: &ListStart,
    limit: usize,
    found: &mut Vec<Found>,
) -> Result<()> {
    let text = |value: &str| Value::Text(value.to_owned());
    let mut read = |sql: &str, params: Vec<Value>| -> Result<usize> {
        let rows = sql::query_all(conn, sql, rusqlite::params_from_iter(params), |row| {
            Ok(Found {
                date: row.get(0)?,
                key: row.get(1)?,
                scope: scope.to_owned(),
            })
        })?;
        let count = rows.len();
        found.extend(rows);
        Ok(count)
    };

    let among_undated = match start {
        ListStart::After(MailPosition { date: None, key }) => Some(key),
        _ => None,
    };
    let mut dated = 0;
    if among_undated.is_none() {
        let mut params = vec![
            text(mailbox),
            text(scope),
            Value::Text(since.map(convert::instant_to_text).unwrap_or_default()),
            Value::Integer(sql_limit(limit)),
        ];
        match start {
            ListStart::After(MailPosition {
                date: Some(date),
                key,
            }) => params.extend([
                Value::Text(convert::instant_to_text(*date)),
                text(key.as_str()),
            ]),
            ListStart::Before(instant) => {
                params.push(Value::Text(convert::instant_to_text(*instant)));
            }
            _ => {}
        }
        dated = read(&dated_sql(start), params)?;
    }
    if since.is_none() && dated < limit {
        let mut params = vec![
            text(mailbox),
            text(scope),
            Value::Integer(sql_limit(limit - dated)),
        ];
        params.extend(among_undated.map(|key| text(key.as_str())));
        read(&undated_sql(among_undated.is_some()), params)?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "tests_keyset.rs"]
mod tests;
