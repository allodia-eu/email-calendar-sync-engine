//! The sorted and narrowed mail list: [`StoreRead::list_mail_ordered`] and
//! [`StoreRead::count_mail`].
//!
//! Unlike the newest-first reads beside it, this one cannot answer from an ordering index: a
//! folder sorted by sender, or narrowed to its unread mail, has to look at every message of the
//! folder before it knows the first page. So the folder is the cost, never the account. A folder's
//! messages are found through `membership_lookup` (one seek per mailbox and scope of its
//! account) and each probes `message` by primary key; a whole account walks `message_account_date`.
//!
//! The keys a row is ranked by, and the unread and flagged rules, are the engine's own functions
//! ([`sender_sort_key`], [`subject_sort_key`], [`importance_rank`], [`MailFlags`]) registered on
//! every connection ([`register_functions`]), so this order and the in-memory store's
//! ([`MailOrder::compare`]) are one definition.
//!
//! [`StoreRead::list_mail_ordered`]: engine_store::StoreRead::list_mail_ordered
//! [`StoreRead::count_mail`]: engine_store::StoreRead::count_mail

use engine_core::{
    ids::{AccountId, MailboxId},
    mail::{Importance, MailFlags},
    search_index::AddressField,
};
use engine_store::{
    MailFilter, MailListRow, MailListScope, MailOrder, MailSortKey, Result, SortDirection,
    importance_rank, sender_sort_key, subject_sort_key,
};
use rusqlite::{Connection, functions::FunctionFlags, types::Value};

use super::{COLUMNS, read_row, sql_limit};
use crate::{convert, sql};

/// Which mail a listing reads, owned so it can cross onto the blocking pool.
#[derive(Debug, Clone)]
pub(crate) enum Scope {
    Accounts(Vec<AccountId>),
    FiledIn(Vec<(AccountId, MailboxId)>),
}

impl Scope {
    /// The owned scope, or `None` when it names nothing.
    pub(crate) fn own(scope: MailListScope<'_>) -> Option<Self> {
        if scope.is_empty() {
            return None;
        }
        Some(match scope {
            MailListScope::Accounts(accounts) => Self::Accounts(accounts.to_vec()),
            MailListScope::FiledIn(pairs) => Self::FiledIn(pairs.to_vec()),
        })
    }
}

/// A [`MailFilter`], owned, its addresses already in the address index's form.
#[derive(Debug, Clone)]
pub(crate) enum Filter {
    Unread,
    Flagged,
    HasAttachment,
    AddressedTo(Vec<String>),
}

impl Filter {
    pub(crate) fn own(filter: MailFilter<'_>) -> Self {
        match filter {
            MailFilter::Unread => Self::Unread,
            MailFilter::Flagged => Self::Flagged,
            MailFilter::HasAttachment => Self::HasAttachment,
            MailFilter::AddressedTo(addresses) => {
                Self::AddressedTo(engine_store::normalized_addresses(addresses))
            }
        }
    }
}

const SENDER_KEY: &str = "mail_sender_key";
const SUBJECT_KEY: &str = "mail_subject_key";
const IMPORTANCE_RANK: &str = "mail_importance_rank";
const IS_UNREAD: &str = "mail_is_unread";
const IS_FLAGGED: &str = "mail_is_flagged";

/// Registers the functions this listing ranks and filters with. Called for every connection the
/// pool opens, since a function belongs to one connection.
///
/// # Errors
///
/// Returns [`StoreError::Backend`](engine_store::StoreError::Backend) if SQLite refuses one.
pub(crate) fn register_functions(conn: &Connection) -> Result<()> {
    let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
    conn.create_scalar_function(SENDER_KEY, 2, flags, |ctx| {
        let name: Option<String> = ctx.get(0)?;
        let addr: Option<String> = ctx.get(1)?;
        Ok(sender_sort_key(name.as_deref(), addr.as_deref()))
    })
    .map_err(convert::backend)?;
    conn.create_scalar_function(SUBJECT_KEY, 1, flags, |ctx| {
        let subject: Option<String> = ctx.get(0)?;
        Ok(subject_sort_key(subject.as_deref()))
    })
    .map_err(convert::backend)?;
    conn.create_scalar_function(IMPORTANCE_RANK, 1, flags, |ctx| {
        let token: String = ctx.get(0)?;
        Ok(importance_rank(
            Importance::parse(&token).unwrap_or_default(),
        ))
    })
    .map_err(convert::backend)?;
    conn.create_scalar_function(IS_UNREAD, 1, flags, |ctx| {
        Ok(stored_flags(ctx.get(0)?).is_unread())
    })
    .map_err(convert::backend)?;
    conn.create_scalar_function(IS_FLAGGED, 1, flags, |ctx| {
        Ok(stored_flags(ctx.get(0)?).flagged())
    })
    .map_err(convert::backend)
}

/// The flags column as the row reads it: an unknown bit ignored, a corrupt value none.
fn stored_flags(bits: i64) -> MailFlags {
    MailFlags::from_bits(u32::try_from(bits).unwrap_or_default())
}

/// The rows of `scope` meeting `filter`, ranked by `order`, capped at `limit`.
///
/// # Errors
///
/// Returns [`StoreError::Backend`](engine_store::StoreError::Backend) on a backend failure or a
/// corrupt stored row.
pub(crate) fn list(
    conn: &Connection,
    scope: &Scope,
    filter: Option<&Filter>,
    order: MailOrder,
    limit: usize,
) -> Result<Vec<MailListRow>> {
    let mut params = Vec::new();
    let source = source(scope, filter, &mut params);
    params.push(Value::Integer(sql_limit(limit)));
    let sql = format!("SELECT {COLUMNS} FROM {source} {} LIMIT ?", order_by(order));
    let raw = sql::query_all(conn, &sql, rusqlite::params_from_iter(params), read_row)?;
    raw.into_iter().map(MailListRow::try_from).collect()
}

/// How many rows of `scope` meet `filter`.
///
/// # Errors
///
/// Returns [`StoreError::Backend`](engine_store::StoreError::Backend) on a backend failure.
pub(crate) fn count(conn: &Connection, scope: &Scope, filter: Option<&Filter>) -> Result<usize> {
    let mut params = Vec::new();
    let sql = format!(
        "SELECT count(*) FROM {}",
        source(scope, filter, &mut params)
    );
    let counted = sql::query_opt(conn, &sql, rusqlite::params_from_iter(params), |row| {
        row.get::<_, i64>(0)
    })?;
    Ok(counted.map_or(0, |n| usize::try_from(n).unwrap_or_default()))
}

/// `message m` narrowed to `scope` and `filter`, through its `WHERE`, binding its values into
/// `params` in order (each placeholder is a bare `?`).
fn source(scope: &Scope, filter: Option<&Filter>, params: &mut Vec<Value>) -> String {
    let mut sql = match scope {
        Scope::Accounts(accounts) => {
            params.extend(accounts.iter().map(|a| Value::Text(a.as_str().to_owned())));
            format!(
                "message m INDEXED BY message_account_date WHERE m.account IN ({})",
                marks(accounts.len())
            )
        }
        Scope::FiledIn(pairs) => {
            // One seek per pair: the pair's account's scopes, then the mailbox's members in each.
            // `UNION` keeps a message filed in two of the mailboxes once. `CROSS JOIN` keeps the
            // folder as the outer loop, so the account's other mail is never visited.
            let walks: Vec<&str> = pairs
                .iter()
                .map(|(account, mailbox)| {
                    params.push(Value::Text(mailbox.as_str().to_owned()));
                    params.push(Value::Text(account.as_str().to_owned()));
                    "SELECT b.scope_key, b.provider_key FROM membership b \
                     WHERE b.kind = 'mailbox' AND b.value = ? \
                     AND b.scope_key IN (SELECT s.scope_key FROM sync_scope s WHERE s.account = ?)"
                })
                .collect();
            format!(
                "({}) f CROSS JOIN message m \
                 ON m.scope_key = f.scope_key AND m.provider_key = f.provider_key WHERE 1",
                walks.join(" UNION ")
            )
        }
    };
    if let Some(filter) = filter {
        sql.push_str(" AND ");
        sql.push_str(&condition(filter, params));
    }
    sql
}

fn condition(filter: &Filter, params: &mut Vec<Value>) -> String {
    match filter {
        Filter::Unread => format!("{IS_UNREAD}(m.flags)"),
        Filter::Flagged => format!("{IS_FLAGGED}(m.flags)"),
        Filter::HasAttachment => "m.has_attachment != 0".to_owned(),
        // Nobody named: nothing is addressed to them.
        Filter::AddressedTo(addresses) if addresses.is_empty() => "0".to_owned(),
        Filter::AddressedTo(addresses) => {
            params.push(Value::Text(
                convert::address_field_text(AddressField::To).to_owned(),
            ));
            params.push(Value::Text(
                convert::address_field_text(AddressField::Cc).to_owned(),
            ));
            params.extend(addresses.iter().map(|a| Value::Text(a.clone())));
            format!(
                "EXISTS (SELECT 1 FROM mail_address a \
                 WHERE a.scope_key = m.scope_key AND a.provider_key = m.provider_key \
                 AND a.field IN (?, ?) AND a.addr IN ({}))",
                marks(addresses.len())
            )
        }
    }
}

/// The `ORDER BY` of [`MailOrder::compare`]: the key, absent last, then `list_mail`'s own order.
fn order_by(order: MailOrder) -> String {
    let key = match order.key {
        MailSortKey::Date => "m.date_utc".to_owned(),
        MailSortKey::Sender => format!("{SENDER_KEY}(m.from_name, m.from_addr)"),
        MailSortKey::Subject => format!("{SUBJECT_KEY}(m.subject)"),
        MailSortKey::Size => "m.size_octets".to_owned(),
        MailSortKey::Importance => format!("{IMPORTANCE_RANK}(m.importance)"),
        MailSortKey::Flagged => format!("{IS_FLAGGED}(m.flags)"),
    };
    let direction = match order.direction {
        SortDirection::Ascending => "ASC",
        SortDirection::Descending => "DESC",
    };
    format!(
        "ORDER BY ({key}) IS NULL, {key} {direction}, \
         m.date_utc DESC, m.account DESC, m.scope_key DESC, m.provider_key DESC"
    )
}

/// `?, ?, …` for an `IN` list of `count` values.
fn marks(count: usize) -> String {
    vec!["?"; count].join(", ")
}

#[cfg(test)]
#[path = "tests_ordered.rs"]
mod tests;
