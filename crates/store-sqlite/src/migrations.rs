//! Forward-only schema migrations, keyed on `PRAGMA user_version`.
//!
//! `user_version` is a free integer in the SQLite database header (no extra
//! table). On open, [`migrate`] reads it, runs every not-yet-applied step in
//! order — each in its own transaction so a step and its version bump commit
//! atomically — and stops. A fresh database is at version 0 and gets every step;
//! an up-to-date database is a no-op, which takes no write lock.
//!
//! **Several openers may run this at once** on one file, as threads or as processes: each step is
//! applied by whichever takes the write lock first, and the others skip it ([`apply_from`]). One
//! that waits a whole busy timeout in which no step is committed fails, leaving the store as the
//! steps committed so far made it, and opens on a later try. An upgrade that takes longer in all
//! does not fail it.
//!
//! **Forward-only.** There are no down-migrations: the store is a re-derivable
//! cache of provider data, so a reshaping change can drop and rebuild
//! `object`/`fts_doc`/`event_occurrence` (and force a re-sync) rather than copy
//! data forward — only `pending_op` holds non-re-derivable user writes and must
//! be migrated data-preservingly. Opening a database whose version is *newer*
//! than this build knows about is refused rather than silently mishandled.
//!
//! Re-deriving is cheap only when it costs a *local* pass. A step that would otherwise force a
//! re-**sync** — every message downloaded again over the network, which the user watches — carries
//! a [`backfill`](crate::backfill) step instead: it fills the new shape from `object`, which
//! already holds the normalized record, by running the engine's own projection over it.
//!
//! [`mailbox_count`] is not a step: it is derived from other tables and made again at open wherever
//! it is missing or different, so it needs no version (`store-and-sync.md`, "Objects outside the
//! schema version").
//!
//! Postgres will use the same discipline later via a `schema_migrations` table
//! (it has no `user_version`); the migration SQL stays per-store because the
//! dialects differ, while the portable query layer lives in `engine-search`.

use engine_store::{Result, SchemaStatus, StoreError};
use rusqlite::{Connection, ErrorCode, Transaction, TransactionBehavior};

use crate::{backfill, convert::backend, dav_rekey, mailbox_count, schema};

/// One migration step: its DDL, and optionally a data move that must land with it.
///
/// A step that adds a table whose contents are a function of what the store already holds needs
/// the move to commit in the same transaction as the DDL, so a database is never at the new
/// version with the new table empty. The move is pinned to its own version rather than borrowing
/// the live write path, which moves on.
struct Migration {
    sql: &'static str,
    fill: Option<fn(&Transaction<'_>) -> Result<()>>,
}

impl Migration {
    /// A step that is only DDL.
    const fn sql(sql: &'static str) -> Self {
        Self { sql, fill: None }
    }

    /// A step whose new shape is filled from what the store already holds, in the same
    /// transaction.
    const fn filled(sql: &'static str, fill: fn(&Transaction<'_>) -> Result<()>) -> Self {
        Self {
            sql,
            fill: Some(fill),
        }
    }
}

/// The ordered migration steps. Index `i` is schema version `i + 1`; the stored
/// `user_version` is the count applied. **Append only** — never edit or reorder a
/// shipped step.
const MIGRATIONS: &[Migration] = &[
    Migration::sql(schema::V1),
    Migration::sql(schema::V2),
    Migration::sql(schema::V3),
    Migration::sql(schema::V4),
    Migration::sql(schema::V5),
    Migration::sql(schema::V6),
    Migration::sql(schema::V7),
    Migration::sql(schema::V8),
    Migration::sql(schema::V9),
    Migration::filled(schema::V10, backfill::msgid_refs),
    Migration::sql(schema::V11),
    Migration::sql(schema::V12),
    Migration::sql(schema::V13),
    Migration::sql(schema::V14),
    Migration::sql(schema::V15),
    Migration::sql(schema::V16),
    Migration::sql(schema::V17),
    Migration::filled(schema::V18, backfill::fixed_width_instants),
    Migration::sql(schema::V19),
    Migration::sql(schema::V20),
    Migration::sql(schema::V21),
    Migration::sql(schema::V22),
    Migration::sql(schema::V23),
    Migration::sql(schema::V24),
    Migration::sql(schema::V25),
    Migration::filled(schema::V26, dav_rekey::dav_hrefs),
    Migration::sql(schema::V27),
    Migration::sql(schema::V28),
];

/// Brings `conn` up to the latest schema version, with the objects that stand outside it.
///
/// # Errors
///
/// Returns [`StoreError::Backend`] if a step fails or the database is newer than
/// this build understands.
pub(crate) fn migrate(conn: &mut Connection) -> Result<SchemaStatus> {
    let status = run(conn, MIGRATIONS)?;
    // Without it reads are only slower, so a full disk or a lock held too long does not fail the
    // open; the next one tries again. What a newer build has upgraded meanwhile is refused.
    if mailbox_count::install(conn).is_err() {
        refuse_newer(conn)?;
    }
    Ok(status)
}

/// Brings `conn` to schema `version` and no further: the shape an older build left a store in.
#[cfg(test)]
pub(crate) fn migrate_to(conn: &mut Connection, version: usize) -> Result<SchemaStatus> {
    run(conn, &MIGRATIONS[..version])
}

/// The version-driven runner, parameterized over the step list for testing.
fn run(conn: &mut Connection, migrations: &[Migration]) -> Result<SchemaStatus> {
    let found = applied_steps(conn, migrations)?;
    let moved = apply_from(conn, migrations, found)?;
    let expected = u32::try_from(migrations.len()).map_err(backend)?;
    Ok(SchemaStatus {
        version: expected,
        expected,
        // `None` when nothing moved: an already-current store, or a fresh one that had no
        // version to move *from*. A host logs the pair, so "0 → 9" would be noise on every
        // first launch while "7 → 9" is the answer to a support question.
        migrated_from: (moved && found > 0).then(|| u32::try_from(found).unwrap_or(u32::MAX)),
    })
}

/// How many of `migrations` the database holds: its `user_version`.
fn applied_steps(conn: &Connection, migrations: &[Migration]) -> Result<usize> {
    let current: i64 = conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .map_err(backend)?;
    let applied = usize::try_from(current).map_err(backend)?;
    if applied > migrations.len() {
        return Err(StoreError::Backend(format!(
            "database schema version {applied} is newer than this build ({})",
            migrations.len()
        )));
    }
    Ok(applied)
}

/// Refuses a database whose schema is newer than this build's, for a write whose meaning a newer
/// build may have changed. Inside a write transaction the answer holds until it ends.
pub(crate) fn refuse_newer(conn: &Connection) -> Result<()> {
    applied_steps(conn, MIGRATIONS).map(drop)
}

/// Applies every step after the first `applied` that the database does not hold yet, and says
/// whether it applied any.
///
/// Another opener of the same file may be upgrading it too, and `applied` was read before this
/// one held any lock. Each step therefore takes the write lock first (`BEGIN IMMEDIATE`) and
/// reads the version again under it, where nobody else can move it.
///
/// SQLite's waiting for a lock is a poll, not a queue, and an opener in the middle of an upgrade
/// takes the lock again as soon as it has committed a step, so another may wait out its busy
/// timeout though no step lasts that long. That is a failure only where the version stood still
/// meanwhile: where it moved, this one waits again, and where the store is current it is done
/// without the lock.
fn apply_from(conn: &mut Connection, migrations: &[Migration], mut applied: usize) -> Result<bool> {
    let mut moved = false;
    while applied < migrations.len() {
        // "Unchecked" is about nesting, which the exclusive borrow of `conn` rules out; a shared
        // one here leaves the connection free to read where the lock was not to be had.
        let tx = match Transaction::new_unchecked(conn, TransactionBehavior::Immediate) {
            Ok(tx) => tx,
            Err(err) => {
                let locked = err.sqlite_error_code() == Some(ErrorCode::DatabaseBusy);
                let now = applied_steps(conn, migrations)?;
                if !locked || now == applied {
                    return Err(backend(err));
                }
                applied = now;
                continue;
            }
        };
        applied = applied_steps(&tx, migrations)?;
        let Some(step) = migrations.get(applied) else {
            break;
        };
        mailbox_count::uninstall(&tx)?;
        tx.execute_batch(step.sql).map_err(backend)?;
        if let Some(fill) = step.fill {
            fill(&tx)?;
        }
        applied += 1;
        // `user_version` is a transaction-safe header write, so the step and the
        // version bump commit together; it cannot be bound, so format the checked
        // integer in directly.
        tx.execute_batch(&format!("PRAGMA user_version = {applied};"))
            .map_err(backend)?;
        tx.commit().map_err(backend)?;
        moved = true;
    }
    Ok(moved)
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_account_label;
#[cfg(test)]
mod tests_expansion_tzdata;
#[cfg(test)]
mod tests_mailbox_date;
#[cfg(test)]
mod tests_open_race;
#[cfg(test)]
mod tests_outside_version;
#[cfg(test)]
mod tests_server_state;
