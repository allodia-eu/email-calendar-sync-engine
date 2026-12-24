//! When a message arrived, where the server gave no time or none that can be read: which rows this
//! device dated, reading those dates back, and bringing back one that lies ahead of the clock.

use std::collections::BTreeMap;

use engine_core::{ids::ProviderKey, time::UtcDateTime};
use engine_store::Result;
use rusqlite::{Connection, ErrorCode, params_from_iter};

use crate::{
    convert::{self, backend},
    object_ops::KEYS_PER_STATEMENT,
    sql,
};

/// The arrival the server gave for the message whose object is `o`, as SQL: `NULL` where it gave
/// none, and for a payload that does not parse, which no reader can take an arrival from.
///
/// The row's own `date_utc` cannot say it: that is this device's date where the server gave none.
pub(crate) const SERVER_ARRIVAL: &str =
    "CASE WHEN json_valid(o.payload) THEN json_extract(o.payload, '$.received_at') END";

/// Brings every message the server gave no arrival for, and whose date lies after `now`, back to
/// `now`. It cannot have arrived later, so the date is a `Date` header's an older build let stand
/// in, or was given while the device's clock ran ahead. Such a message would lead every list
/// until then, since the row keeps its date and a delta does not write the message again.
///
/// Run on every open. The date index finds the rows ahead of the clock, so a store without one
/// costs one seek and takes no write lock. A store another connection is writing to is left as it
/// is: a later open brings the dates back, and the open must not fail over them.
///
/// # Errors
///
/// Returns [`StoreError::Backend`](engine_store::StoreError::Backend) on any other failure.
pub(crate) fn bring_back(conn: &Connection, now: UtcDateTime) -> Result<()> {
    let ahead = format!(
        "date_utc > ?1 AND EXISTS (
             SELECT 1 FROM object o
              WHERE o.scope_key = message.scope_key AND o.provider_key = message.provider_key
                AND {SERVER_ARRIVAL} IS NULL)"
    );
    let now = convert::instant_to_text(now);
    let any: bool = conn
        .query_row(
            &format!("SELECT EXISTS (SELECT 1 FROM message WHERE {ahead})"),
            [&now],
            |row| row.get(0),
        )
        .map_err(backend)?;
    if !any {
        return Ok(());
    }
    match conn.execute(
        &format!("UPDATE message SET date_utc = ?1 WHERE {ahead}"),
        [&now],
    ) {
        Err(err) if err.sqlite_error_code() == Some(ErrorCode::DatabaseBusy) => Ok(()),
        done => done.map(drop).map_err(backend),
    }
}

/// The dates of `scope_key`'s messages named by `keys`
/// ([`StoreRead::mail_arrivals`](engine_store::StoreRead::mail_arrivals)).
pub(crate) fn of_keys(
    conn: &Connection,
    scope_key: &str,
    keys: &[String],
) -> Result<BTreeMap<ProviderKey, UtcDateTime>> {
    let mut dates = BTreeMap::new();
    for chunk in keys.chunks(KEYS_PER_STATEMENT) {
        let marks = vec!["?"; chunk.len()].join(", ");
        let rows: Vec<(String, String)> = sql::query_all(
            conn,
            &format!(
                "SELECT provider_key, date_utc FROM message
                  WHERE scope_key = ? AND provider_key IN ({marks}) AND date_utc IS NOT NULL"
            ),
            params_from_iter(std::iter::once(scope_key).chain(chunk.iter().map(String::as_str))),
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        for (key, date) in rows {
            dates.insert(
                ProviderKey::new(key).map_err(backend)?,
                convert::parse_instant(&date)?,
            );
        }
    }
    Ok(dates)
}
