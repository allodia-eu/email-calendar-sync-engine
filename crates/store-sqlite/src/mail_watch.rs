//! Reporting what a write changed of the stored mail, from SQLite itself.
//!
//! Triggers on the rows a message is read from, and on the payloads of the outbox (`LISTED_EDITS`),
//! call a function of ours for every row inserted,
//! updated or deleted, whichever statement, foreign key or other trigger did it. The writer
//! connection is the only one that writes, so they see every change, and no write path reports for
//! itself. They name no column, so a column added later is watched too. They are `TEMP` triggers:
//! this connection's own, and no part of the file or its schema version.
//!
//! SQLite's hooks for the same job do not serve. The update hook is silent for a `WITHOUT ROWID`
//! table, which `message` and `membership` are. The preupdate hook and the session extension are
//! not, but `rusqlite` generates its bindings when either is on, so every machine that builds the
//! engine would need `libclang`.
//!
//! The function only notes keys. They are the open transaction's until the commit hook runs, and
//! are dropped by the rollback hook. [`SqliteStore::call`] tells the watchers once the write has
//! returned and the writer is free. A commit that fails in the disk write itself has run its commit
//! hook by then, so its messages may be named although nothing changed.
//!
//! [`SqliteStore::call`]: crate::SqliteStore::call

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use engine_core::{
    ids::AccountId,
    sync::{ObjectKind, SyncScope},
    write::ResourceKey,
};
use engine_store::{MailChangeLog, MailChanged, MailWatchers, Result};
use rusqlite::{
    Connection,
    functions::{Context, FunctionFlags},
};

use crate::convert::backend;

/// The tables a message is read from. Each keeps the scope and the message a row belongs to as
/// `scope_key` and `provider_key`.
const TABLES: [&str; 2] = ["message", "membership"];

/// Tells the message of an op as the op's payload comes and goes, which is when a queued edit
/// enters `StoreRead::list_mail_edits` and leaves it. A payload that goes with its op finds no op
/// left, so the op tells for it.
const LISTED_EDITS: &str = "\
CREATE TEMP TRIGGER payload_insert_told AFTER INSERT ON main.pending_op_payload
BEGIN SELECT edit_listed(account, resource_key) FROM pending_op WHERE id = NEW.op_id; END;
CREATE TEMP TRIGGER payload_delete_told AFTER DELETE ON main.pending_op_payload
BEGIN SELECT edit_listed(account, resource_key) FROM pending_op WHERE id = OLD.op_id; END;
CREATE TEMP TRIGGER op_delete_told AFTER DELETE ON main.pending_op
BEGIN SELECT edit_listed(OLD.account, OLD.resource_key); END;
";

/// The mail changes of the writer connection, and who is told of them.
#[derive(Debug)]
pub(crate) struct MailWatch {
    log: Arc<Mutex<Log>>,
    pub(crate) watchers: MailWatchers,
}

#[derive(Debug, Default)]
struct Log {
    /// Of the transaction under way.
    open: MailChangeLog,
    /// Committed, and not told yet.
    committed: MailChangeLog,
    /// The scope of the last row seen and the account it holds messages of, if it does: a write
    /// stays in one scope for many rows.
    scope: (String, Option<AccountId>),
}

impl MailWatch {
    /// Watches everything `conn` writes from now on.
    pub(crate) fn attach(conn: &mut Connection) -> Result<Self> {
        let log = Arc::new(Mutex::new(Log::default()));
        let seen = Arc::clone(&log);
        conn.create_scalar_function("mail_changed", -1, FunctionFlags::SQLITE_UTF8, move |row| {
            note_all(&mut lock(&seen), row)
        })
        .map_err(backend)?;
        for table in TABLES {
            for (event, rows) in [
                ("INSERT", "NEW.scope_key, NEW.provider_key"),
                ("DELETE", "OLD.scope_key, OLD.provider_key"),
                (
                    "UPDATE",
                    "NEW.scope_key, NEW.provider_key, OLD.scope_key, OLD.provider_key",
                ),
            ] {
                conn.execute_batch(&format!(
                    "CREATE TEMP TRIGGER {table}_{event}_told AFTER {event} ON main.{table}
                     BEGIN SELECT mail_changed({rows}); END;"
                ))
                .map_err(backend)?;
            }
        }
        let seen = Arc::clone(&log);
        conn.create_scalar_function("edit_listed", 2, FunctionFlags::SQLITE_UTF8, move |row| {
            let (account, resource) = (row.get::<String>(0)?, row.get::<String>(1)?);
            if let (Ok(account), Ok(resource)) = (
                AccountId::try_from(account.as_str()),
                ResourceKey::new(resource),
            ) && let Some(key) = resource.message()
            {
                lock(&seen).open.note(&account, key);
            }
            Ok(true)
        })
        .map_err(backend)?;
        conn.execute_batch(LISTED_EDITS).map_err(backend)?;
        let seen = Arc::clone(&log);
        conn.commit_hook(Some(move || {
            let Log {
                open, committed, ..
            } = &mut *lock(&seen);
            committed.absorb(open);
            false
        }))
        .map_err(backend)?;
        let seen = Arc::clone(&log);
        conn.rollback_hook(Some(move || lock(&seen).open.clear()))
            .map_err(backend)?;
        Ok(Self {
            log,
            watchers: MailWatchers::default(),
        })
    }

    /// What was committed since the last call.
    pub(crate) fn committed(&self) -> Vec<MailChanged> {
        lock(&self.log).committed.take()
    }
}

/// No writer of the log leaves it half changed, so one that panicked is no reason to stop.
fn lock(log: &Mutex<Log>) -> MutexGuard<'_, Log> {
    log.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Log {
    /// Notes a row of message `key` in the scope stored as `scope`, where that scope holds mail.
    fn note(&mut self, scope: &str, key: &str) {
        if self.scope.0 != scope {
            let account = serde_json::from_str::<SyncScope>(scope)
                .ok()
                .filter(|scope| scope.object_kind() == Some(ObjectKind::Message))
                .map(|scope| scope.account().clone());
            self.scope = (scope.to_owned(), account);
        }
        if let Some(account) = &self.scope.1 {
            self.open.note(account, key);
        }
    }
}

/// Notes each scope and message `row` names, in pairs.
fn note_all(log: &mut Log, row: &Context<'_>) -> rusqlite::Result<bool> {
    for at in (0..row.len()).step_by(2) {
        log.note(row.get_raw(at).as_str()?, row.get_raw(at + 1).as_str()?);
    }
    Ok(true)
}

#[cfg(test)]
mod tests;
