//! The rows a message's shown state and its server sets live in.

use std::collections::BTreeSet;

use engine_core::{
    mail::{Keyword, MailFlags},
    search_index::MembershipKind,
};
use engine_store::Result;
use rusqlite::{OptionalExtension, Transaction};

use crate::{convert, derived_ops::replace_kind, sql};

pub(super) fn server_set(
    tx: &Transaction<'_>,
    account: &str,
    key: &str,
    kind: MembershipKind,
) -> Result<Option<BTreeSet<String>>> {
    let stored: Option<String> = tx
        .query_row(
            "SELECT vals FROM server_state
              WHERE account = ?1 AND provider_key = ?2 AND kind = ?3",
            (account, key, convert::membership_kind_text(kind)),
            |row| row.get(0),
        )
        .optional()
        .map_err(convert::backend)?;
    stored
        .map(|json| serde_json::from_str(&json).map_err(convert::backend))
        .transpose()
}

pub(super) fn drop_server_set(
    tx: &Transaction<'_>,
    account: &str,
    key: &str,
    kind: MembershipKind,
) -> Result<()> {
    sql::execute(
        tx,
        "DELETE FROM server_state WHERE account = ?1 AND provider_key = ?2 AND kind = ?3",
        (account, key, convert::membership_kind_text(kind)),
    )?;
    Ok(())
}

pub(super) fn store_server_set(
    tx: &Transaction<'_>,
    account: &str,
    key: &str,
    kind: MembershipKind,
    values: &BTreeSet<String>,
) -> Result<()> {
    let json = serde_json::to_string(values).map_err(convert::backend)?;
    sql::execute(
        tx,
        "INSERT INTO server_state (account, provider_key, kind, vals) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(account, provider_key, kind) DO UPDATE SET vals = excluded.vals",
        (account, key, convert::membership_kind_text(kind), json),
    )?;
    Ok(())
}

/// What one of `account`'s rows for `key` holds on `kind`, or `None` when the store holds none.
pub(super) fn held_values(
    tx: &Transaction<'_>,
    account: &str,
    key: &str,
    kind: MembershipKind,
) -> Result<Option<BTreeSet<String>>> {
    let scope: Option<String> = tx
        .query_row(
            "SELECT scope_key FROM message WHERE account = ?1 AND provider_key = ?2 LIMIT 1",
            (account, key),
            |row| row.get(0),
        )
        .optional()
        .map_err(convert::backend)?;
    scope
        .map(|scope| row_values(tx, &scope, key, kind))
        .transpose()
}

pub(super) fn scope_row_account(
    tx: &Transaction<'_>,
    scope_key: &str,
    key: &str,
) -> Result<Option<String>> {
    tx.query_row(
        "SELECT account FROM message WHERE scope_key = ?1 AND provider_key = ?2",
        (scope_key, key),
        |row| row.get(0),
    )
    .optional()
    .map_err(convert::backend)
}

pub(super) fn row_values(
    tx: &Transaction<'_>,
    scope_key: &str,
    key: &str,
    kind: MembershipKind,
) -> Result<BTreeSet<String>> {
    let mut stmt = tx
        .prepare(
            "SELECT value FROM membership
              WHERE scope_key = ?1 AND provider_key = ?2 AND kind = ?3",
        )
        .map_err(convert::backend)?;
    let values = stmt
        .query_map(
            (scope_key, key, convert::membership_kind_text(kind)),
            |row| row.get::<_, String>(0),
        )
        .map_err(convert::backend)?;
    values
        .collect::<rusqlite::Result<_>>()
        .map_err(convert::backend)
}

/// Writes `values` as what every one of `account`'s rows for `key` shows on `kind`: its
/// memberships of that kind, and for the keyword axis the `flags` bitfield beside them, the two
/// places a message's keywords live. A message is always filed somewhere, so a change that would
/// leave it in no mailbox is not shown: where it lands (a Gmail message with no label left is in
/// the archive) is the next sync's to say.
pub(super) fn show(
    tx: &Transaction<'_>,
    account: &str,
    key: &str,
    kind: MembershipKind,
    values: &BTreeSet<String>,
) -> Result<()> {
    if kind == MembershipKind::Mailbox && values.is_empty() {
        return Ok(());
    }
    let flags = (kind == MembershipKind::Keyword).then(|| {
        let keywords: BTreeSet<Keyword> = values
            .iter()
            .filter_map(|value| Keyword::new(value.as_str()).ok())
            .collect();
        i64::from(MailFlags::from_keywords(&keywords).bits())
    });
    let values: Vec<String> = values.iter().cloned().collect();
    let scopes: Vec<String> = {
        let mut stmt = tx
            .prepare("SELECT scope_key FROM message WHERE account = ?1 AND provider_key = ?2")
            .map_err(convert::backend)?;
        let rows = stmt
            .query_map((account, key), |row| row.get::<_, String>(0))
            .map_err(convert::backend)?;
        rows.collect::<rusqlite::Result<_>>()
            .map_err(convert::backend)?
    };
    for scope in scopes {
        if let Some(flags) = flags {
            sql::execute(
                tx,
                "UPDATE message SET flags = ?3 WHERE scope_key = ?1 AND provider_key = ?2",
                (scope.as_str(), key, flags),
            )?;
        }
        replace_kind(tx, &scope, key, kind, &values)?;
    }
    Ok(())
}
