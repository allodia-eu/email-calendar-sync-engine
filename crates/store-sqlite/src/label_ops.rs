//! An account's labels: the list it keeps (`account_label`) and the labels its messages carry.

use std::collections::BTreeSet;

use engine_core::{
    ids::AccountId,
    mail::{Category, Keyword, Label, LabelColour, LabelId},
};
use engine_store::{Result, StoreError};
use rusqlite::Connection;

use crate::{convert::backend, sql};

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

/// The label keywords and categories the account's stored messages carry, read per scope from the
/// membership index (`membership_lookup` covers it), never from a message.
pub(crate) fn in_use(conn: &Connection, account: &AccountId) -> Result<BTreeSet<LabelId>> {
    let scopes = sql::query_all(
        conn,
        "SELECT scope_key FROM sync_scope WHERE account = ?1",
        [account.as_str()],
        |row| row.get::<_, String>(0),
    )?;
    let mut labels = BTreeSet::new();
    for scope in &scopes {
        for value in distinct_values(conn, scope, "keyword")? {
            let keyword = Keyword::new(value.as_str()).map_err(corrupt)?;
            if LabelId::is_label_keyword(&keyword) {
                labels.insert(LabelId::Keyword(keyword));
            }
        }
        for value in distinct_values(conn, scope, "category")? {
            labels.insert(LabelId::Category(
                Category::new(value.as_str()).map_err(corrupt)?,
            ));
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

fn corrupt(err: impl core::fmt::Display) -> StoreError {
    StoreError::Backend(format!("corrupt stored label: {err}"))
}
