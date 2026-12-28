//! `mailbox_count`: how many messages each mailbox holds and how many are unread, kept by SQLite.
//!
//! One row per scope and mailbox, for a mailbox that holds mail. Triggers on the two tables that
//! decide the numbers, `message` and `membership`, move it with every row they gain, lose or
//! change, whichever statement did it, so no write path counts for itself. A queued edit shown
//! early writes those same rows, so it is counted as it is shown.
//!
//! **The objects here are outside the schema version**, and in the file: an older build still opens
//! it, and its writes keep the counts too. What may be added this way is a rule of
//! `store-and-sync.md`, "Objects outside the schema version".

use std::collections::{BTreeMap, BTreeSet};

use engine_store::Result;
use rusqlite::{Connection, Transaction, TransactionBehavior};

use crate::{convert::backend, migrations, sql};

/// The names of all of them, whichever build made them.
const NAMES: &str = "mailbox_count*";

const TABLE: &str = "CREATE TABLE mailbox_count (
    scope_key TEXT    NOT NULL,
    mailbox   TEXT    NOT NULL,
    total     INTEGER NOT NULL,
    unread    INTEGER NOT NULL,
    PRIMARY KEY (scope_key, mailbox)
) STRICT, WITHOUT ROWID";

/// A mailbox that holds nothing has no row.
const EMPTIED: &str = "CREATE TRIGGER mailbox_count_emptied
AFTER UPDATE OF total ON mailbox_count WHEN NEW.total = 0
BEGIN
    DELETE FROM mailbox_count WHERE scope_key = NEW.scope_key AND mailbox = NEW.mailbox;
END";

/// A message read or unread where it is, the commonest change of all: one statement, where the
/// general form below takes two.
const FLAGGED: &str =
    "CREATE TRIGGER mailbox_count_message_flagged AFTER UPDATE OF flags ON message
WHEN ((NEW.flags & 5) = 0) <> ((OLD.flags & 5) = 0)
 AND NEW.scope_key = OLD.scope_key AND NEW.provider_key = OLD.provider_key
BEGIN
    UPDATE mailbox_count SET unread = unread + ((NEW.flags & 5) = 0) - ((OLD.flags & 5) = 0)
     WHERE scope_key = NEW.scope_key AND mailbox IN (
        SELECT value FROM membership
         WHERE scope_key = NEW.scope_key AND provider_key = NEW.provider_key AND kind = 'mailbox');
END";

/// The counts as the rows give them. The mailbox index is walked in its own order, so nothing is
/// sorted.
const FROM_ROWS: &str = "SELECT b.scope_key, b.value AS mailbox, count(*) AS total,
       sum((m.flags & 5) = 0) AS unread
  FROM membership b
  JOIN message m ON m.scope_key = b.scope_key AND m.provider_key = b.provider_key
 WHERE b.kind = 'mailbox' GROUP BY b.value, b.scope_key";

/// Adds to the counts, or with `sign` `-` takes from them, what `source` selects: a scope, a
/// mailbox and the `flags` of a message it holds.
///
/// Unread is neither `$seen` (1) nor `$draft` (4):
/// [`MailFlags::is_unread`](engine_core::mail::MailFlags::is_unread), in SQL.
fn moved(sign: &str, source: &str) -> String {
    format!(
        "
    INSERT INTO mailbox_count (scope_key, mailbox, total, unread)
    SELECT scope_key, mailbox, {sign}1, {sign}((flags & 5) = 0) FROM ({source}) WHERE true
    ON CONFLICT (scope_key, mailbox) DO UPDATE
       SET total = total + excluded.total, unread = unread + excluded.unread;"
    )
}

/// What `row` (`NEW` or `OLD`) of `message` counts for: once in each mailbox it is filed in.
fn message(sign: &str, row: &str) -> String {
    moved(
        sign,
        &format!(
            "SELECT scope_key, value AS mailbox, {row}.flags AS flags FROM membership
          WHERE scope_key = {row}.scope_key AND provider_key = {row}.provider_key
            AND kind = 'mailbox'"
        ),
    )
}

/// What `row` of `membership` counts for: once, where it files a message the store holds.
fn membership(sign: &str, row: &str) -> String {
    moved(
        sign,
        &format!(
            "SELECT scope_key, {row}.value AS mailbox, flags FROM message
          WHERE scope_key = {row}.scope_key AND provider_key = {row}.provider_key
            AND {row}.kind = 'mailbox'"
        ),
    )
}

/// The statements that make the table and its triggers, as SQLite records them.
///
/// A message and its memberships are written and removed by separate statements, in either order. A
/// pair is counted by whichever of its two rows comes last, and taken away by whichever goes
/// first.
fn objects() -> [String; 9] {
    let trigger = |name: &str, when: &str, does: String| {
        format!("CREATE TRIGGER mailbox_count_{name} AFTER {when}\nBEGIN{does}\nEND")
    };
    [
        TABLE.to_owned(),
        EMPTIED.to_owned(),
        trigger("message_insert", "INSERT ON message", message("", "NEW")),
        trigger("message_delete", "DELETE ON message", message("-", "OLD")),
        FLAGGED.to_owned(),
        trigger(
            "message_update",
            "UPDATE OF scope_key, provider_key ON message
WHEN NEW.scope_key <> OLD.scope_key OR NEW.provider_key <> OLD.provider_key",
            message("", "NEW") + &message("-", "OLD"),
        ),
        trigger(
            "membership_insert",
            "INSERT ON membership WHEN NEW.kind = 'mailbox'",
            membership("", "NEW"),
        ),
        trigger(
            "membership_delete",
            "DELETE ON membership WHEN OLD.kind = 'mailbox'",
            membership("-", "OLD"),
        ),
        trigger(
            "membership_update",
            "UPDATE OF scope_key, provider_key, kind, value ON membership",
            membership("", "NEW") + &membership("-", "OLD"),
        ),
    ]
}

/// Sees to it that the table and its triggers are there as this build makes them. Where they are,
/// this takes no write lock; where one is missing or different, they are all made again and the
/// mail is counted, in one transaction.
///
/// # Errors
///
/// Returns [`StoreError::Backend`](engine_store::StoreError::Backend) on a backend failure, such
/// as a write lock another connection holds past the busy timeout.
pub(crate) fn install(conn: &mut Connection) -> Result<()> {
    let objects = objects();
    if installed(conn, &objects)? {
        return Ok(());
    }
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(backend)?;
    migrations::refuse_newer(&tx)?;
    // Another opener may have made them while this one waited for the lock.
    if installed(&tx, &objects)? {
        return Ok(());
    }
    uninstall(&tx)?;
    tx.execute_batch(&objects.join(";\n")).map_err(backend)?;
    fill(&tx)?;
    tx.commit().map_err(backend)
}

/// Drops all of it. A schema step runs without it: SQLite refuses to rename a table a trigger
/// names while that name is gone, which is how a step rebuilds one.
///
/// # Errors
///
/// Returns [`StoreError::Backend`](engine_store::StoreError::Backend) on a backend failure.
pub(crate) fn uninstall(tx: &Transaction<'_>) -> Result<()> {
    let found = sql::query_all(
        tx,
        "SELECT type, name FROM sqlite_master WHERE name GLOB ?1",
        [NAMES],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
    )?;
    for (kind, name) in found {
        // `IF EXISTS`: a table takes its triggers with it.
        tx.execute_batch(&format!("DROP {kind} IF EXISTS \"{name}\";"))
            .map_err(backend)?;
    }
    Ok(())
}

/// Whether the counts can be read: the file holds them as this build makes them.
pub(crate) fn kept(conn: &Connection) -> Result<bool> {
    installed(conn, &objects())
}

/// What a read takes the counts from, as a table: `mailbox_count`, or where it is not `kept` the
/// rows themselves, which costs a walk of all mail.
pub(crate) fn source(kept: bool) -> String {
    if kept {
        "mailbox_count".to_owned()
    } else {
        format!("({FROM_ROWS})")
    }
}

/// Whether the file holds exactly `objects`.
fn installed(conn: &Connection, objects: &[String]) -> Result<bool> {
    let found = sql::query_all(
        conn,
        "SELECT sql FROM sqlite_master WHERE name GLOB ?1",
        [NAMES],
        |row| row.get::<_, String>(0),
    )?;
    Ok(found.iter().collect::<BTreeSet<_>>() == objects.iter().collect())
}

/// Writes the counts of the rows into the empty table.
fn fill(tx: &Transaction<'_>) -> Result<()> {
    sql::execute(tx, &format!("INSERT INTO mailbox_count {FROM_ROWS}"), [])?;
    Ok(())
}

/// Counts the mail again and corrects what is held where it differs, and returns how many
/// mailboxes did. Counts the open could not make are made first.
///
/// # Errors
///
/// Returns [`StoreError::Backend`](engine_store::StoreError::Backend) on a backend failure.
pub(crate) fn recount(conn: &mut Connection) -> Result<usize> {
    install(conn)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(backend)?;
    let counted = counts(&tx, FROM_ROWS)?;
    let held = counts(
        &tx,
        "SELECT scope_key, mailbox, total, unread FROM mailbox_count",
    )?;
    let mailboxes: BTreeSet<_> = counted.keys().chain(held.keys()).collect();
    let differed = mailboxes
        .into_iter()
        .filter(|&mailbox| counted.get(mailbox) != held.get(mailbox))
        .count();
    if differed > 0 {
        sql::execute(&tx, "DELETE FROM mailbox_count", [])?;
        fill(&tx)?;
    }
    tx.commit().map_err(backend)?;
    Ok(differed)
}

/// The total and unread count of each scope and mailbox that `query` gives.
fn counts(conn: &Connection, query: &str) -> Result<BTreeMap<(String, String), (i64, i64)>> {
    let rows = sql::query_all(conn, query, [], |row| {
        Ok(((row.get(0)?, row.get(1)?), (row.get(2)?, row.get(3)?)))
    })?;
    Ok(rows.into_iter().collect())
}

#[cfg(test)]
mod tests;
