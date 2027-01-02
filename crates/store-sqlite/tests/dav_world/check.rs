//! What a store holds once the href migration has run over `dav_world`.

use std::collections::BTreeSet;

use engine_core::{calendar::Event, contact::ContactCard, dav_href::DavHref, sync::SyncScope};
use rusqlite::{Connection, types::Value};

pub(crate) fn canonical(id: &str) -> bool {
    DavHref::respell(id).is_ok_and(|spelled| spelled == id)
}

fn strings(conn: &Connection, sql: &str) -> Vec<String> {
    let mut stmt = conn.prepare(sql).expect("prepare");
    stmt.query_map([], |row| row.get::<_, String>(0))
        .expect("query")
        .map(|row| row.expect("row"))
        .collect()
}

/// The accounts that are CalDAV and CardDAV, as the world builds them.
const DAV: [&str; 2] = ["stalwart", "sabre"];

fn dav_scope(key: &str) -> bool {
    DAV.iter()
        .any(|a| key.contains(&format!("\"account\":\"{a}\"")))
}

/// Every key-like value of a DAV row, with where it was read.
pub(crate) fn dav_keys(conn: &Connection) -> Vec<(String, String)> {
    let mut keys = Vec::new();
    let per_scope = [
        ("object", "provider_key"),
        ("fts_doc", "provider_key"),
        ("event_index", "provider_key"),
        ("event_participant", "provider_key"),
        ("embedding", "provider_key"),
        ("membership", "provider_key"),
        ("event_occurrence", "event"),
    ];
    for (table, column) in per_scope {
        let sql = format!("SELECT scope_key, {column} FROM {table}");
        let mut stmt = conn.prepare(&sql).expect("prepare");
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .expect("query");
        for row in rows {
            let (scope, key) = row.expect("row");
            if dav_scope(&scope) {
                keys.push((format!("{table}.{column}"), key));
            }
        }
    }
    for scope in strings(conn, "SELECT scope_key FROM sync_scope")
        .into_iter()
        .chain(strings(
            conn,
            "SELECT scope_key FROM contact_source_availability",
        ))
    {
        if dav_scope(&scope) {
            keys.extend(
                scope_ids(&scope)
                    .into_iter()
                    .map(|id| ("scope".to_owned(), id)),
            );
        }
    }
    for (scope, value) in pairs(
        conn,
        "SELECT scope_key, value FROM membership WHERE kind = 'calendar'",
    ) {
        if dav_scope(&scope) {
            keys.push(("membership.value".into(), value));
        }
    }
    for contact in strings(
        conn,
        "SELECT contact FROM person_source WHERE account IN ('stalwart', 'sabre')",
    ) {
        keys.push(("person_source.contact".into(), contact));
    }
    for contact in strings(
        conn,
        "SELECT contact FROM contact_photo WHERE account IN ('stalwart', 'sabre')",
    ) {
        keys.push(("contact_photo.contact".into(), contact));
    }
    for resource in strings(
        conn,
        "SELECT resource_key FROM pending_op WHERE account IN ('stalwart', 'sabre')
          AND (resource_key LIKE 'contact:%' OR resource_key LIKE 'contact-create:%')",
    ) {
        let id = resource.split_once(':').expect("prefix").1.to_owned();
        keys.push(("pending_op.resource_key".into(), id));
    }
    keys
}

fn scope_ids(scope_key: &str) -> Vec<String> {
    match serde_json::from_str::<SyncScope>(scope_key).expect("scope") {
        SyncScope::DavCollection { collection, .. } => vec![collection.as_str().to_owned()],
        SyncScope::CardDavAddressBook { address_book, .. } => {
            vec![address_book.as_str().to_owned()]
        }
        _ => Vec::new(),
    }
}

/// The ids inside every DAV payload: stored objects, queued writes and people.
pub(crate) fn payload_ids(conn: &Connection) -> Vec<(String, String)> {
    let mut ids = Vec::new();
    for (scope, payload) in pairs(conn, "SELECT scope_key, payload FROM object") {
        if !dav_scope(&scope) {
            continue;
        }
        if scope.contains("DavCollection\"") {
            let event: Event = serde_json::from_str(&payload).expect("event");
            ids.push(("event.id".into(), event.id.as_str().to_owned()));
            ids.extend(
                event
                    .calendars
                    .iter()
                    .map(|c| ("event.calendars".into(), c.as_str().to_owned())),
            );
        } else if scope.contains("CardDavAddressBook\"") {
            let card: ContactCard = serde_json::from_str(&payload).expect("card");
            ids.push(("card.id".into(), card.id.as_str().to_owned()));
            ids.extend(
                card.address_books
                    .iter()
                    .map(|b| ("card.books".into(), b.as_str().to_owned())),
            );
        }
    }
    for (account, payload) in pairs(
        conn,
        "SELECT o.account, p.payload FROM pending_op o JOIN pending_op_payload p ON p.op_id = o.id",
    ) {
        if !DAV.contains(&account.as_str()) {
            continue;
        }
        let value: serde_json::Value = serde_json::from_str(&payload).expect("json");
        for field in ["event", "calendar", "address_book"] {
            if let Some(id) = value.get(field).and_then(|v| v.as_str()) {
                ids.push((format!("op.{field}"), id.to_owned()));
            }
        }
        if let Some(id) = value.as_str() {
            ids.push(("op.contact".into(), id.to_owned()));
        }
        if let Some(id) = value.pointer("/card/id").and_then(|v| v.as_str()) {
            ids.push(("op.card.id".into(), id.to_owned()));
        }
    }
    for (_, payload) in pairs(conn, "SELECT id, payload FROM person") {
        let value: serde_json::Value = serde_json::from_str(&payload).expect("json");
        for source in value["sources"].as_array().expect("sources") {
            if DAV.contains(&source["account"].as_str().expect("account")) {
                ids.push((
                    "person.source".into(),
                    source["contact"].as_str().expect("id").to_owned(),
                ));
            }
        }
    }
    ids
}

fn pairs(conn: &Connection, sql: &str) -> Vec<(String, String)> {
    let mut stmt = conn.prepare(sql).expect("prepare");
    stmt.query_map([], |r| {
        Ok((
            match r.get::<_, Value>(0)? {
                Value::Integer(i) => i.to_string(),
                Value::Text(t) => t,
                other => format!("{other:?}"),
            },
            r.get::<_, String>(1)?,
        ))
    })
    .expect("query")
    .map(|row| row.expect("row"))
    .collect()
}

/// Every row of every table, as text: what "unchanged" is compared on. Without the column a step
/// after this one adds to `sync_scope`, which a store from before it does not have.
pub(crate) fn dump(conn: &Connection, only: impl Fn(&str, &[Value]) -> bool) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let tables = strings(
        conn,
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'
            AND name NOT LIKE '%_fts%' AND name NOT LIKE 'fts_index%' ORDER BY name",
    );
    for table in tables {
        let mut stmt = conn
            .prepare(&format!("SELECT * FROM {table}"))
            .expect("prepare");
        let columns: Vec<usize> = (0..stmt.column_count())
            .filter(|i| stmt.column_name(*i).expect("name") != "unreadable_by")
            .collect();
        let rows = stmt
            .query_map([], |row| {
                columns
                    .iter()
                    .map(|i| row.get::<_, Value>(*i))
                    .collect::<Result<Vec<_>, _>>()
            })
            .expect("query");
        for row in rows {
            let row = row.expect("row");
            if only(&table, &row) {
                out.insert(format!("{table}: {row:?}"));
            }
        }
    }
    out
}

/// Rows that belong to the account that is not DAV, or to no account at all.
pub(crate) fn not_dav(table: &str, row: &[Value]) -> bool {
    let text = format!("{row:?}");
    let dav = DAV
        .iter()
        .any(|a| text.contains(&format!("\"{a}\"")) || text.contains(&format!("{a}\\\"")));
    !dav && (text.contains("jmap") || table == "meta")
}
