//! An account's labels: the list it keeps (`account_label`) and the labels its messages carry.

use std::collections::BTreeSet;

use engine_core::{
    ids::AccountId,
    mail::{Category, Keyword, Label, LabelColour, LabelId},
};
use engine_store::{LabelRewrite, Result};
use rusqlite::Connection;

use crate::{
    convert::{self, backend},
    sql,
};

/// Replaces `account`'s rows with `labels`, in order, in one transaction.
pub(crate) fn replace(conn: &mut Connection, account: &AccountId, labels: &[Label]) -> Result<()> {
    let tx = conn.transaction().map_err(backend)?;
    sql::execute(
        &tx,
        "DELETE FROM account_label WHERE account = ?1",
        [account.as_str()],
    )?;
    for (position, label) in labels.iter().enumerate() {
        let colour = label
            .colour
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(backend)?;
        sql::execute(
            &tx,
            "INSERT INTO account_label (account, position, label_id, name, colour)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            (
                account.as_str(),
                i64::try_from(position).map_err(backend)?,
                label.id.to_string(),
                &label.name,
                colour,
            ),
        )?;
    }
    tx.commit().map_err(backend)
}

/// `account`'s listed labels, in the order it listed them.
pub(crate) fn listed(conn: &Connection, account: &AccountId) -> Result<Vec<Label>> {
    let rows = sql::query_all(
        conn,
        "SELECT label_id, name, colour FROM account_label WHERE account = ?1 ORDER BY position",
        [account.as_str()],
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        },
    )?;
    rows.into_iter()
        .map(|(id, name, colour)| {
            let id = id.parse::<LabelId>().map_err(backend)?;
            let colour = colour
                .map(|text| serde_json::from_str::<LabelColour>(&text))
                .transpose()
                .map_err(backend)?;
            Ok(Label::new(id, name).with_colour(colour))
        })
        .collect()
}

/// Renames or removes one label on every message of `account`: its membership rows, and the
/// server baselines (`server_state`) kept for messages with a queued change.
pub(crate) fn rewrite(
    conn: &mut Connection,
    account: &AccountId,
    rewrite: &LabelRewrite,
) -> Result<()> {
    let kind = convert::membership_kind_text(rewrite.kind());
    let tx = conn.transaction().map_err(backend)?;
    let scopes = scope_keys(&tx, account)?;
    for scope in &scopes {
        for value in distinct_values(&tx, scope, kind)? {
            let Some(change) = rewrite.apply(&value) else {
                continue;
            };
            if let Some(new) = change {
                // A message that already carries the new label keeps its one row.
                sql::execute(
                    &tx,
                    "UPDATE OR IGNORE membership SET value = ?4
                     WHERE scope_key = ?1 AND kind = ?2 AND value = ?3",
                    (scope.as_str(), kind, &value, new),
                )?;
            }
            sql::execute(
                &tx,
                "DELETE FROM membership WHERE scope_key = ?1 AND kind = ?2 AND value = ?3",
                (scope.as_str(), kind, &value),
            )?;
        }
    }
    let baselines = sql::query_all(
        &tx,
        "SELECT provider_key, vals FROM server_state WHERE account = ?1 AND kind = ?2",
        (account.as_str(), kind),
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
    )?;
    for (key, vals) in baselines {
        let values: Vec<String> = serde_json::from_str(&vals).map_err(backend)?;
        let mut rewritten: BTreeSet<String> = BTreeSet::new();
        for value in values {
            match rewrite.apply(&value) {
                None => rewritten.insert(value),
                Some(Some(new)) => rewritten.insert(new.to_owned()),
                Some(None) => false,
            };
        }
        sql::execute(
            &tx,
            "UPDATE server_state SET vals = ?4
             WHERE account = ?1 AND provider_key = ?2 AND kind = ?3",
            (
                account.as_str(),
                key,
                kind,
                serde_json::to_string(&rewritten).map_err(backend)?,
            ),
        )?;
    }
    tx.commit().map_err(backend)
}

fn scope_keys(conn: &Connection, account: &AccountId) -> Result<Vec<String>> {
    sql::query_all(
        conn,
        "SELECT scope_key FROM sync_scope WHERE account = ?1",
        [account.as_str()],
        |row| row.get::<_, String>(0),
    )
}

/// The label keywords and categories the account's stored messages carry, read per scope from the
/// membership index (`membership_lookup` covers it), never from a message.
pub(crate) fn in_use(conn: &Connection, account: &AccountId) -> Result<BTreeSet<LabelId>> {
    let scopes = scope_keys(conn, account)?;
    let mut labels = BTreeSet::new();
    // A stored value the id types reject is skipped, as the in-memory store does.
    for scope in &scopes {
        for value in distinct_values(conn, scope, "keyword")? {
            if let Ok(keyword) = Keyword::new(value)
                && LabelId::is_label_keyword(&keyword)
            {
                labels.insert(LabelId::Keyword(keyword));
            }
        }
        for value in distinct_values(conn, scope, "category")? {
            if let Ok(category) = Category::new(value) {
                labels.insert(LabelId::Category(category));
            }
        }
    }
    Ok(labels)
}

fn distinct_values(conn: &Connection, scope: &str, kind: &str) -> Result<Vec<String>> {
    sql::query_all(
        conn,
        "SELECT DISTINCT value FROM membership WHERE scope_key = ?1 AND kind = ?2",
        (scope, kind),
        |row| row.get::<_, String>(0),
    )
}
