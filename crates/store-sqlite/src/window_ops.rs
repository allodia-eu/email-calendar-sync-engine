//! The per-scope **expansion window**: the horizon an event scope's occurrence rows are
//! materialized over, and the zone they were resolved through.
//!
//! Kept beside the scope's lease and cursor because it is the same kind of fact — what this
//! scope's rows currently *mean* — and written under the same fencing token as the rows
//! themselves. `store-and-sync.md` states why it must be the store's: a pass that re-derives
//! one changed event clears that event's occurrence rows outright (or a moved event would
//! ghost), so it has to put back the whole window the host expanded, not whichever horizon
//! its caller happened to hold.
//!
//! The scope's **collection tag** lives here too, for the same reason: it says which state of
//! the collection the scope's rows are, and it is written with the cursor. So does its **fetch
//! window**, the date range a windowed event scope's cursor was opened over: inside it the rows
//! are the server's whole calendar, outside it only what happened to arrive.

use engine_core::{
    sync::SyncState,
    time::{ExpansionWindow, Horizon, TimeZoneId, TzdataVersion},
    version::CollectionTag,
};
use engine_store::Result;
use rusqlite::{Connection, OptionalExtension, Transaction};

use crate::{convert, scope_ops, sql};

/// What a cursor apply records with the cursor.
pub(crate) struct CursorRecord {
    /// The cursor itself.
    pub(crate) cursor: String,
    /// The version of the reader that took it ([`SyncScope::reader_version`]).
    ///
    /// [`SyncScope::reader_version`]: engine_core::sync::SyncScope::reader_version
    pub(crate) reader_version: u32,
    /// The collection tag; `None` clears the recorded one.
    pub(crate) collection_tag: Option<String>,
    /// The window the cursor was opened over; `None` leaves the recorded one.
    pub(crate) fetch_window: Option<Horizon>,
}

#[cfg(test)]
impl CursorRecord {
    /// A cursor recorded alone: no tag, and the fetch window left as it is.
    pub(crate) fn bare(cursor: &str) -> Self {
        Self {
            cursor: cursor.to_owned(),
            reader_version: 1,
            collection_tag: None,
            fetch_window: None,
        }
    }
}

/// Records `record` on the scope, inside the apply's transaction.
///
/// # Errors
///
/// Returns [`StoreError::Backend`](engine_store::StoreError::Backend) on a backend failure.
pub(crate) fn record_cursor(
    tx: &Transaction<'_>,
    scope_key: &str,
    record: &CursorRecord,
) -> Result<()> {
    sql::execute(
        tx,
        "UPDATE sync_scope SET cursor = ?1, collection_tag = ?2, reader_version = ?3
          WHERE scope_key = ?4",
        (
            &record.cursor,
            record.collection_tag.as_deref(),
            record.reader_version,
            scope_key,
        ),
    )?;
    if let Some(window) = record.fetch_window {
        sql::execute(
            tx,
            "UPDATE sync_scope SET fetch_start = ?1, fetch_end = ?2 WHERE scope_key = ?3",
            (
                convert::instant_to_text(window.start()),
                convert::instant_to_text(window.end()),
                scope_key,
            ),
        )?;
    }
    Ok(())
}

/// Records the window this scope's occurrence rows are now materialized over, gated by
/// the lease token — the same gate as the write that produced them.
///
/// # Errors
///
/// Returns [`StoreError::StaleLease`] if the token is no longer current, or
/// [`StoreError::Backend`] on a backend failure.
pub(crate) fn set_expansion_window(
    conn: &mut Connection,
    scope_key: &str,
    token: u64,
    window: &ExpansionWindow,
) -> Result<()> {
    let tx = conn.transaction().map_err(convert::backend)?;
    scope_ops::check_token(&tx, scope_key, token)?;
    tx.execute(
        "UPDATE sync_scope
            SET horizon_start = ?1, horizon_end = ?2, expansion_zone = ?3, expansion_tzdata = ?4
          WHERE scope_key = ?5",
        (
            convert::instant_to_text(window.horizon.start()),
            convert::instant_to_text(window.horizon.end()),
            window.zone.as_str(),
            window.tzdata.as_str(),
            scope_key,
        ),
    )
    .map_err(convert::backend)?;
    tx.commit().map_err(convert::backend)?;
    Ok(())
}

/// The window a scope's occurrence rows are materialized over, or `None` if nothing has
/// expanded them yet (or the scope holds no occurrences at all).
///
/// # Errors
///
/// Returns [`StoreError::Backend`] on a backend failure, or if a stored window cannot be
/// parsed back (which would be store corruption, not host input).
pub(crate) fn expansion_window(
    conn: &Connection,
    scope_key: &str,
) -> Result<Option<ExpansionWindow>> {
    type Row = (
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let row: Option<Row> = conn
        .query_row(
            "SELECT horizon_start, horizon_end, expansion_zone, expansion_tzdata
               FROM sync_scope WHERE scope_key = ?1",
            [scope_key],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()
        .map_err(convert::backend)?;
    let Some((Some(start), Some(end), Some(zone), tzdata)) = row else {
        return Ok(None);
    };
    let horizon = Horizon::new(
        convert::parse_instant(&start)?,
        convert::parse_instant(&end)?,
    )
    .map_err(convert::backend)?;
    let zone = TimeZoneId::iana(&zone).map_err(convert::backend)?;
    // A window recorded before v25 names no release: empty, which no build carries.
    let tzdata = TzdataVersion::new(tzdata.unwrap_or_default());
    Ok(Some(ExpansionWindow::new(horizon, zone, tzdata)))
}

/// The cursor and the collection tag recorded for a scope, where the reader that recorded them has
/// version `reader_version`; neither where another did, so the next pass is a snapshot.
///
/// The one place a stored cursor or tag is read, which makes it the one place the version is
/// compared. Nothing clears the row: a pass of a build with another reader may still record a
/// cursor after this build opened the store, and that one does not count either.
///
/// # Errors
///
/// Returns [`StoreError::Backend`](engine_store::StoreError::Backend) on a backend failure.
pub(crate) fn recorded(
    conn: &Connection,
    scope_key: &str,
    reader_version: u32,
) -> Result<(Option<SyncState>, Option<CollectionTag>)> {
    let row: Option<(Option<String>, Option<String>)> = sql::query_opt(
        conn,
        "SELECT cursor, collection_tag FROM sync_scope
          WHERE scope_key = ?1 AND reader_version = ?2",
        (scope_key, reader_version),
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let (cursor, tag) = row.unwrap_or_default();
    Ok((cursor.map(SyncState::new), tag.map(CollectionTag::new)))
}

/// The window a windowed event scope's cursor was opened over, if one was recorded.
///
/// # Errors
///
/// Returns [`StoreError::Backend`](engine_store::StoreError::Backend) on a backend failure, or if
/// a stored window cannot be parsed back (store corruption).
pub(crate) fn fetch_window(conn: &Connection, scope_key: &str) -> Result<Option<Horizon>> {
    let row: Option<(Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT fetch_start, fetch_end FROM sync_scope WHERE scope_key = ?1",
            [scope_key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(convert::backend)?;
    let Some((Some(start), Some(end))) = row else {
        return Ok(None);
    };
    Horizon::new(
        convert::parse_instant(&start)?,
        convert::parse_instant(&end)?,
    )
    .map(Some)
    .map_err(convert::backend)
}
