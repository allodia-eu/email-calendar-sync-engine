//! Every table and every key-like column is either rewritten by the step or says why it is not,
//! so a table added later fails here until someone decides.

use std::collections::BTreeSet;

use super::keyed::{BY_ACCOUNT, BY_SCOPE, DERIVED, Table};

/// Tables the step does not touch, with why.
const UNTOUCHED: &[(&str, &str)] = &[
    ("account_label", "mail"),
    ("contact_state", "a counter"),
    ("mail_address", "mail"),
    ("mailbox_count", "mail"),
    ("message", "mail"),
    ("message_body", "mail"),
    ("message_source", "mail"),
    ("meta", "engine markers"),
    ("msgid_ref", "mail"),
    ("person_alias", "person ids, not hrefs"),
    ("person_email", "addresses"),
    ("recipient_coverage", "mail"),
    ("recipient_index_state", "mail"),
    ("recipient_observation", "mail"),
    ("server_state", "mail"),
    ("source_attachment", "mail"),
];

/// Columns the step rewrites outside the keyed tables: (table, column).
const REWRITTEN: &[(&str, &str)] = &[
    ("sync_scope", "scope_key"),
    ("object", "scope_key"),
    ("object", "provider_key"),
    ("object", "payload"),
    ("pending_op", "resource_key"),
    ("pending_op_payload", "payload"),
    ("person", "payload"),
];

/// Key-like columns that hold no DAV id, with why.
const NOT_HREFS: &[(&str, &str, &str)] = &[
    ("pending_op", "idempotency_key", "a token the caller minted"),
    ("pending_op", "depends_on", "other ops, by id"),
    (
        "contact_photo",
        "resource",
        "a digest of a URI, not a key of ours",
    ),
    ("meta", "key", "an engine marker name"),
    ("message", "scope_key", "mail"),
    ("message", "provider_key", "mail"),
    ("message", "thread_id", "mail"),
    ("message", "change_key", "mail"),
    ("meta", "value", "an engine marker"),
    ("message", "message_id", "mail"),
    ("mail_address", "scope_key", "mail"),
    ("mail_address", "provider_key", "mail"),
    ("msgid_ref", "scope_key", "mail"),
    ("msgid_ref", "provider_key", "mail"),
    ("msgid_ref", "msgid", "mail"),
    ("mailbox_count", "scope_key", "mail"),
    ("mailbox_count", "mailbox", "mail"),
    ("message_source", "provider_key", "mail"),
    ("message_body", "provider_key", "mail"),
    ("server_state", "provider_key", "mail"),
    ("source_attachment", "provider_key", "mail"),
    ("recipient_observation", "source_message", "mail"),
];

const KEY_LIKE: &[&str] = &[
    "contact",
    "event",
    "calendar",
    "value",
    "resource",
    "address_book",
    "mailbox",
    "folder",
    "source_message",
    "msgid",
    "thread_id",
    "message_id",
    "depends_on",
    "key",
];

fn key_like(column: &str) -> bool {
    column.ends_with("_key") || KEY_LIKE.contains(&column)
}

fn covered() -> BTreeSet<(String, String)> {
    let mut covered: BTreeSet<(String, String)> = REWRITTEN
        .iter()
        .map(|(t, c)| ((*t).to_owned(), (*c).to_owned()))
        .collect();
    let keyed: Vec<&Table> = DERIVED
        .iter()
        .chain([&BY_SCOPE])
        .chain(BY_ACCOUNT)
        .collect();
    for table in keyed {
        for column in table.ids {
            covered.insert((table.name.to_owned(), table.pk[column.at].to_owned()));
        }
        if let Some(scope) = table.scope {
            covered.insert((table.name.to_owned(), table.pk[scope].to_owned()));
        }
    }
    covered
}

/// The tables of a database at the latest schema, which is where a table added later shows.
fn real_tables() -> Vec<(String, Vec<String>)> {
    let mut conn = rusqlite::Connection::open_in_memory().unwrap();
    crate::migrations::migrate(&mut conn).unwrap();
    let names: Vec<String> = conn
        .prepare(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'
               AND name NOT LIKE 'fts_index%' AND name NOT LIKE 'message_body_fts%' ORDER BY name",
        )
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    names
        .into_iter()
        .map(|name| {
            let columns = conn
                .prepare(&format!("SELECT name FROM pragma_table_info('{name}')"))
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            (name, columns)
        })
        .collect()
}

#[test]
fn every_key_like_column_is_rewritten_or_says_why_it_is_not() {
    let covered = covered();
    let mut unclassified = Vec::new();
    for (table, columns) in real_tables() {
        for column in columns.iter().filter(|c| key_like(c)) {
            let known = covered.contains(&(table.clone(), column.clone()))
                || NOT_HREFS.iter().any(|(t, c, _)| *t == table && c == column);
            if !known {
                unclassified.push(format!("{table}.{column}"));
            }
        }
    }
    assert!(unclassified.is_empty(), "classify: {unclassified:?}");
}

#[test]
fn every_table_is_rewritten_or_untouched_on_purpose() {
    let rewritten: BTreeSet<String> = covered().into_iter().map(|(t, _)| t).collect();
    let mut unclassified = Vec::new();
    for (table, _) in real_tables() {
        let untouched = UNTOUCHED.iter().any(|(t, _)| *t == table);
        if rewritten.contains(&table) == untouched {
            unclassified.push(table);
        }
    }
    // `pending_op` and `contact_photo` also carry columns listed above; a table in both lists, or
    // in neither, is a table nobody decided about.
    assert!(unclassified.is_empty(), "classify: {unclassified:?}");
}

#[test]
fn nothing_is_classified_that_does_not_exist() {
    let tables = real_tables();
    let has = |table: &str, column: &str| {
        tables
            .iter()
            .any(|(t, columns)| t == table && columns.iter().any(|c| c == column))
    };
    for (table, column) in covered() {
        assert!(has(&table, &column), "{table}.{column}");
    }
    for (table, column, _) in NOT_HREFS {
        assert!(has(table, column), "{table}.{column}");
    }
    for (table, _) in UNTOUCHED {
        assert!(tables.iter().any(|(t, _)| t == table), "{table}");
    }
}
