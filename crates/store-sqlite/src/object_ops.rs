//! Reading many objects of one scope by key, in as few statements as the variable limit allows.

use std::collections::BTreeSet;

use engine_core::ids::ProviderKey;
use engine_store::Result;
use rusqlite::{Connection, params_from_iter};
use serde_json::Value;

use crate::{convert, sql};

/// Keys bound per statement, with the scope in the first parameter: far under SQLite's limit of
/// 32 766 variables, and enough that a page of search hits is one statement.
pub(crate) const KEYS_PER_STATEMENT: usize = 500;

/// The live objects of `scope_key` named by `keys`, ascending by key, each key once.
///
/// `(scope_key, provider_key)` is the `object` primary key, so every statement is `n` probes of
/// that index in one pass of the connection, not `n` round trips through the writer's thread.
///
/// # Errors
///
/// Returns [`StoreError::Backend`](engine_store::StoreError::Backend) on a backend failure or a
/// corrupt payload or key.
pub(crate) fn object_payloads(
    conn: &Connection,
    scope_key: &str,
    keys: &[String],
) -> Result<Vec<(ProviderKey, Value)>> {
    let wanted: Vec<&str> = keys
        .iter()
        .map(String::as_str)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut objects = Vec::with_capacity(wanted.len());
    for chunk in wanted.chunks(KEYS_PER_STATEMENT) {
        let marks = (2..chunk.len() + 2)
            .map(|index| format!("?{index}"))
            .collect::<Vec<_>>()
            .join(", ");
        let rows: Vec<(String, String)> = sql::query_all(
            conn,
            &format!(
                "SELECT provider_key, payload FROM object \
                 WHERE scope_key = ?1 AND provider_key IN ({marks}) ORDER BY provider_key"
            ),
            params_from_iter(std::iter::once(scope_key).chain(chunk.iter().copied())),
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        for (key, payload) in rows {
            let value = serde_json::from_str(&payload).map_err(convert::backend)?;
            objects.push((ProviderKey::new(key).map_err(convert::backend)?, value));
        }
    }
    Ok(objects)
}

#[cfg(test)]
mod tests {
    use rusqlite::Connection;

    use super::{KEYS_PER_STATEMENT, object_payloads};

    fn store_with(keys: impl Iterator<Item = String>) -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        crate::migrations::migrate(&mut conn).unwrap();
        for key in keys {
            conn.execute(
                "INSERT INTO object (scope_key, provider_key, payload) VALUES ('s', ?1, '{}')",
                [key],
            )
            .unwrap();
        }
        conn
    }

    #[test]
    fn more_keys_than_one_statement_binds_are_read_in_order_and_once() {
        let total = KEYS_PER_STATEMENT * 2 + 7;
        let conn = store_with((0..total).map(|i| format!("k{i:05}")));
        // Every stored key, one absent key per chunk, and every key named twice.
        let mut asked: Vec<String> = (0..total).map(|i| format!("k{i:05}")).collect();
        asked.extend((0..total).map(|i| format!("k{i:05}")));
        asked.extend(["absent-1".to_owned(), "z-absent-2".to_owned()]);
        let found = object_payloads(&conn, "s", &asked).unwrap();
        let keys: Vec<&str> = found.iter().map(|(key, _)| key.as_str()).collect();
        let mut expected: Vec<String> = (0..total).map(|i| format!("k{i:05}")).collect();
        expected.sort();
        assert_eq!(keys, expected);
    }

    #[test]
    fn another_scope_and_no_keys_read_back_empty() {
        let conn = store_with(["a".to_owned()].into_iter());
        let found =
            |scope: &str, keys: &[String]| object_payloads(&conn, scope, keys).unwrap().len();
        assert_eq!(found("other", &["a".to_owned()]), 0);
        assert_eq!(found("s", &[]), 0);
        assert_eq!(found("s", &["a".to_owned()]), 1);
    }
}
