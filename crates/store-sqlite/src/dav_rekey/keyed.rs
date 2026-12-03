//! The tables whose primary key holds a DAV id, and the one mover that rewrites them.

use engine_store::Result;
use rusqlite::{Transaction, params_from_iter, types::Value};

use super::{plan::Plan, respell};
use crate::{convert::backend, sql};

/// One column of a table's primary key that holds an id.
pub(super) struct IdColumn {
    /// Its index in [`Table::pk`].
    pub(super) at: usize,
    /// Rewritten only when the primary-key column at `.0` reads `.1`.
    pub(super) when: Option<(usize, &'static str)>,
}

const fn id(at: usize) -> IdColumn {
    IdColumn { at, when: None }
}

/// A table with ids in its primary key.
pub(super) struct Table {
    pub(super) name: &'static str,
    /// The primary-key columns, in order.
    pub(super) pk: &'static [&'static str],
    /// The column rows are selected by: the scope or the account.
    pub(super) filter: &'static str,
    /// The index in `pk` of `scope_key`, for a table keyed by scope.
    pub(super) scope: Option<usize>,
    /// The columns that hold an id. The first is the object's key, where the table is derived
    /// from an object.
    pub(super) ids: &'static [IdColumn],
    /// Ranks two rows that meet under one key: the larger text stays.
    pub(super) rank: &'static str,
}

/// The rows derived from a stored object, keyed by its scope and key.
pub(super) const DERIVED: &[Table] = &[
    Table {
        name: "fts_doc",
        pk: &["scope_key", "provider_key"],
        filter: "scope_key",
        scope: Some(0),
        ids: &[id(1)],
        rank: "'0'",
    },
    Table {
        name: "event_index",
        pk: &["scope_key", "provider_key"],
        filter: "scope_key",
        scope: Some(0),
        ids: &[id(1)],
        rank: "'0'",
    },
    Table {
        name: "event_participant",
        pk: &["scope_key", "provider_key", "role", "addr"],
        filter: "scope_key",
        scope: Some(0),
        ids: &[id(1)],
        rank: "'0'",
    },
    Table {
        name: "embedding",
        pk: &["scope_key", "provider_key", "chunk_ix"],
        filter: "scope_key",
        scope: Some(0),
        ids: &[id(1)],
        rank: "'0'",
    },
    Table {
        name: "membership",
        pk: &["scope_key", "provider_key", "kind", "value"],
        filter: "scope_key",
        scope: Some(0),
        ids: &[
            id(1),
            IdColumn {
                at: 3,
                when: Some((2, "calendar")),
            },
        ],
        rank: "'0'",
    },
    Table {
        name: "event_occurrence",
        pk: &["scope_key", "event", "start_utc", "recurrence_id"],
        filter: "scope_key",
        scope: Some(0),
        ids: &[id(1)],
        rank: "'0'",
    },
];

/// Tables keyed by scope that hold no object.
pub(super) const BY_SCOPE: Table = Table {
    name: "contact_source_availability",
    pk: &["scope_key"],
    filter: "scope_key",
    scope: Some(0),
    ids: &[],
    rank: "'0'",
};

/// Tables keyed by account and contact.
pub(super) const BY_ACCOUNT: &[Table] = &[
    Table {
        name: "person_source",
        pk: &["person_id", "account", "contact"],
        filter: "account",
        scope: None,
        ids: &[id(2)],
        rank: "'0'",
    },
    Table {
        name: "contact_photo",
        pk: &["account", "contact", "resource"],
        filter: "account",
        scope: None,
        ids: &[id(1)],
        // A photo over a recorded absence, then the later fetch (a fixed-width instant).
        rank: "printf('%d', 1 - missing) || fetched_at",
    },
];

/// One row on its way to its new key.
struct Entry {
    old: Vec<Value>,
    new: Vec<Value>,
    rank: String,
}

impl Table {
    fn select(&self) -> String {
        format!(
            "SELECT {}, {} FROM {} WHERE {} = ?1",
            self.pk.join(", "),
            self.rank,
            self.name,
            self.filter
        )
    }

    fn matches(column: &[&str]) -> String {
        column
            .iter()
            .enumerate()
            .map(|(index, name)| format!("{name} = ?{}", index + 1))
            .collect::<Vec<_>>()
            .join(" AND ")
    }

    fn delete(&self, tx: &Transaction<'_>, key: &[Value]) -> Result<()> {
        let sql = format!("DELETE FROM {} WHERE {}", self.name, Self::matches(self.pk));
        sql::execute(tx, &sql, params_from_iter(key.iter()))?;
        Ok(())
    }

    fn relocate(&self, tx: &Transaction<'_>, old: &[Value], new: &[Value]) -> Result<()> {
        let width = self.pk.len();
        let set = self
            .pk
            .iter()
            .enumerate()
            .map(|(index, name)| format!("{name} = ?{}", index + 1))
            .collect::<Vec<_>>()
            .join(", ");
        let wheres = self
            .pk
            .iter()
            .enumerate()
            .map(|(index, name)| format!("{name} = ?{}", width + index + 1))
            .collect::<Vec<_>>()
            .join(" AND ");
        let sql = format!("UPDATE {} SET {set} WHERE {wheres}", self.name);
        sql::execute(tx, &sql, params_from_iter(new.iter().chain(old)))?;
        Ok(())
    }

    /// The key `old` moves to: the scope renamed, every id column respelled.
    fn moved(&self, old: &[Value], new_scope: Option<&str>) -> Vec<Value> {
        let mut new = old.to_vec();
        if let (Some(at), Some(scope)) = (self.scope, new_scope) {
            new[at] = Value::Text(scope.to_owned());
        }
        for column in self.ids {
            if let Some((kind, wanted)) = column.when
                && !matches!(&old[kind], Value::Text(text) if text == wanted)
            {
                continue;
            }
            if let Value::Text(text) = &old[column.at] {
                new[column.at] = Value::Text(respell(text));
            }
        }
        new
    }

    /// The rank of the row at `key`, if there is one.
    fn occupant(&self, tx: &Transaction<'_>, key: &[Value]) -> Result<Option<String>> {
        let sql = format!(
            "SELECT {} FROM {} WHERE {}",
            self.rank,
            self.name,
            Self::matches(self.pk)
        );
        sql::query_opt(tx, &sql, params_from_iter(key.iter()), |row| row.get(0))
    }

    /// Moves every row selected by `units` (the filter value, and the scope it becomes) to its
    /// canonical key. Of rows that meet, the highest-ranked stays, then the one already under
    /// the canonical key, then the one with the smaller old key.
    ///
    /// Only rows whose key changes are held, and each is placed against whatever occupies its
    /// target by a point query: the rows already canonical, which are nearly all of a large
    /// table, are read once and never written.
    pub(super) fn rekey(&self, tx: &Transaction<'_>, units: &[(&str, Option<&str>)]) -> Result<()> {
        let mut moving: Vec<Entry> = Vec::new();
        let select = self.select();
        for (filter, new_scope) in units {
            let mut stmt = tx.prepare_cached(&select).map_err(backend)?;
            let mut rows = stmt.query([filter]).map_err(backend)?;
            let width = self.pk.len();
            while let Some(row) = rows.next().map_err(backend)? {
                let old = (0..width)
                    .map(|index| row.get::<_, Value>(index))
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(backend)?;
                let new = self.moved(&old, *new_scope);
                if new != old {
                    let rank = row.get::<_, String>(width).map_err(backend)?;
                    moving.push(Entry { old, new, rank });
                }
            }
        }
        moving.sort_by_cached_key(|entry| format!("{:?}", entry.old));
        for entry in moving {
            // The row may have gone since it was read: a collision removed it.
            if self.occupant(tx, &entry.old)?.is_none() {
                continue;
            }
            // Whatever is at the target is under its canonical key, or was placed there by an
            // earlier row, which had the smaller old key: it keeps a tie.
            if let Some(held) = self
                .occupant(tx, &entry.new)?
                .filter(|held| *held >= entry.rank)
            {
                let _ = held;
                self.delete(tx, &entry.old)?;
                continue;
            }
            self.delete(tx, &entry.new)?;
            self.relocate(tx, &entry.old, &entry.new)?;
        }
        Ok(())
    }

    /// Removes the rows of one object (the first id column names it).
    fn forget(&self, tx: &Transaction<'_>, scope: &str, key: &str) -> Result<()> {
        let at = self.ids[0].at;
        sql::execute(
            tx,
            &format!(
                "DELETE FROM {} WHERE scope_key = ?1 AND {} = ?2",
                self.name, self.pk[at]
            ),
            (scope, key),
        )?;
        Ok(())
    }
}

/// Removes an object's derived rows: what a dropped duplicate leaves behind.
pub(super) fn forget_derived(tx: &Transaction<'_>, scope: &str, key: &str) -> Result<()> {
    DERIVED
        .iter()
        .try_for_each(|table| table.forget(tx, scope, key))
}

/// Moves every derived row of every DAV scope to its canonical key.
pub(super) fn rekey_derived(tx: &Transaction<'_>, plan: &Plan) -> Result<()> {
    let units: Vec<(&str, Option<&str>)> = plan
        .scopes
        .iter()
        .map(|scope| (scope.old.as_str(), Some(scope.new.as_str())))
        .collect();
    for table in DERIVED {
        table
            .rekey(tx, &units)
            .map_err(|e| backend(format!("{}: {e}", table.name)))?;
    }
    BY_SCOPE.rekey(tx, &units)
}
