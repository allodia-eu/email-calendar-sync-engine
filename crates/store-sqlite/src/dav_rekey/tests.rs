//! The step over hand-built rows: what it leaves alone, and what it keeps when a row cannot be
//! read. The collisions are in `tests_collisions`, the outbox in `tests_outbox`.

use engine_core::{
    calendar::Event,
    contact::ContactCard,
    ids::{AddressBookId, CalendarId, ContactId, EventId, Uid},
    membership::Memberships,
    time::{CalendarDateTime, LocalDateTime},
};
use rusqlite::Connection;

use super::dav_hrefs;
use crate::migrations::migrate_to;

/// The schema before the step.
pub(super) const BEFORE: usize = 25;

pub(super) fn conn() -> Connection {
    let mut conn = Connection::open_in_memory().unwrap();
    migrate_to(&mut conn, BEFORE).unwrap();
    conn
}

pub(super) fn step(conn: &mut Connection) {
    let tx = conn.transaction().unwrap();
    dav_hrefs(&tx).unwrap();
    tx.commit().unwrap();
}

pub(super) fn scope(kind: &str, field: &str, account: &str, id: &str) -> String {
    format!("{{\"{kind}\":{{\"account\":\"{account}\",\"{field}\":\"{id}\"}}}}")
}

pub(super) fn events(account: &str, id: &str) -> String {
    scope("DavCollection", "collection", account, id)
}

pub(super) fn add_scope(
    conn: &Connection,
    key: &str,
    account: &str,
    token: i64,
    cursor: Option<&str>,
) {
    conn.execute(
        "INSERT INTO sync_scope (scope_key, account, token, cursor, collection_tag)
         VALUES (?1, ?2, ?3, ?4, 'tag')",
        (key, account, token, cursor),
    )
    .unwrap();
}

pub(super) fn event(id: &str, calendar: &str, listed: bool) -> Event {
    let start = CalendarDateTime::Floating("2026-08-03T09:30:00".parse::<LocalDateTime>().unwrap());
    let mut event = Event::new(
        EventId::try_from(id).unwrap(),
        Uid::new("uid@example.com").unwrap(),
        Memberships::of_one(CalendarId::try_from(calendar).unwrap()),
        start,
    );
    if listed {
        event.raw_ical = Some(engine_core::raw::RawIcal::new("BEGIN:VCALENDAR"));
        event.revisions.etag = Some(engine_core::version::ETag::new("\"e\""));
    }
    event
}

pub(super) fn card(id: &str, book: &str) -> ContactCard {
    ContactCard::new(
        ContactId::try_from(id).unwrap(),
        Memberships::of_one(AddressBookId::try_from(book).unwrap()),
    )
}

pub(super) fn add_object(conn: &Connection, scope: &str, key: &str, payload: &str) {
    conn.execute(
        "INSERT INTO object (scope_key, provider_key, payload) VALUES (?1, ?2, ?3)",
        (scope, key, payload),
    )
    .unwrap();
}

/// Every row of every table, as text.
pub(super) fn all_rows(conn: &Connection) -> Vec<String> {
    let tables: Vec<String> = conn
        .prepare(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'
               AND name NOT LIKE '%fts%' ORDER BY name",
        )
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let mut rows = Vec::new();
    for table in tables {
        let mut stmt = conn.prepare(&format!("SELECT * FROM {table}")).unwrap();
        let width = stmt.column_count();
        let found = stmt
            .query_map([], |row| {
                (0..width)
                    .map(|i| row.get::<_, rusqlite::types::Value>(i))
                    .collect::<Result<Vec<_>, _>>()
            })
            .unwrap();
        rows.extend(found.map(|row| format!("{table}: {:?}", row.unwrap())));
    }
    rows.sort();
    rows
}

pub(super) fn keys(conn: &Connection, table: &str, column: &str) -> Vec<String> {
    let mut stmt = conn
        .prepare(&format!("SELECT {column} FROM {table} ORDER BY 1"))
        .unwrap();
    stmt.query_map([], |r| r.get::<_, rusqlite::types::Value>(0))
        .unwrap()
        .map(|value| match value.unwrap() {
            rusqlite::types::Value::Text(text) => text,
            other => format!("{other:?}"),
        })
        .collect()
}

const CAL: &str = "/dav/cal/carol%40test.local/default/";
const CAL_CANON: &str = "/dav/cal/carol@test.local/default/";

#[test]
fn a_store_with_no_dav_scope_is_left_as_it_is() {
    let mut conn = conn();
    let jmap = scope("JmapType", "data_type", "acct", "CalendarEvent");
    add_scope(&conn, &jmap, "acct", 3, Some("c"));
    let odd = format!("{CAL}a%2bb.ics");
    let payload = serde_json::to_string(&event(&odd, CAL, true)).unwrap();
    add_object(&conn, &jmap, &odd, &payload);
    conn.execute(
        "INSERT INTO fts_doc (scope_key, provider_key) VALUES (?1, ?2)",
        (&jmap, &odd),
    )
    .unwrap();
    let before = all_rows(&conn);
    step(&mut conn);
    assert_eq!(all_rows(&conn), before);
}

#[test]
fn an_object_moves_with_its_derived_rows_and_the_ids_in_its_payload() {
    let mut conn = conn();
    let old = events("dav", CAL);
    add_scope(&conn, &old, "dav", 4, Some("cursor-1"));
    let key = format!("{CAL}a+b.ics");
    add_object(
        &conn,
        &old,
        &key,
        &serde_json::to_string(&event(&key, CAL, true)).unwrap(),
    );
    conn.execute(
        "INSERT INTO fts_doc (scope_key, provider_key, subject) VALUES (?1, ?2, 'hello')",
        (&old, &key),
    )
    .unwrap();
    conn.execute(
        "INSERT INTO event_index (scope_key, provider_key, has_conference) VALUES (?1, ?2, 0)",
        (&old, &key),
    )
    .unwrap();
    conn.execute("INSERT INTO membership (scope_key, provider_key, kind, value) VALUES (?1, ?2, 'calendar', ?3)", (&old, &key, CAL)).unwrap();
    conn.execute("INSERT INTO membership (scope_key, provider_key, kind, value) VALUES (?1, ?2, 'keyword', 'k%2b')", (&old, &key)).unwrap();
    conn.execute("INSERT INTO event_occurrence (scope_key, event, start_utc, end_utc, recurrence_id) VALUES (?1, ?2, 's', 'e', '')", (&old, &key)).unwrap();
    step(&mut conn);

    let new = events("dav", CAL_CANON);
    let canonical = format!("{CAL_CANON}a%2Bb.ics");
    assert_eq!(
        keys(&conn, "sync_scope", "scope_key"),
        std::slice::from_ref(&new)
    );
    for (table, column) in [
        ("object", "provider_key"),
        ("fts_doc", "provider_key"),
        ("event_index", "provider_key"),
        ("event_occurrence", "event"),
    ] {
        assert_eq!(
            keys(&conn, table, column),
            std::slice::from_ref(&canonical),
            "{table}"
        );
        assert_eq!(
            keys(&conn, table, "scope_key"),
            std::slice::from_ref(&new),
            "{table}"
        );
    }
    assert_eq!(keys(&conn, "membership", "value"), [CAL_CANON, "k%2b"]);
    let payload: Event = serde_json::from_str(&keys(&conn, "object", "payload")[0]).unwrap();
    assert_eq!(payload.id.as_str(), canonical);
    assert!(payload.calendars.iter().all(|c| c.as_str() == CAL_CANON));
    // The cursor is the adapter's to replace, and the tag is cleared so the next listing syncs.
    assert_eq!(keys(&conn, "sync_scope", "cursor"), ["cursor-1"]);
    let tags: Vec<Option<String>> = conn
        .prepare("SELECT collection_tag FROM sync_scope")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(tags, [None]);
    // The full-text index follows the rows it covers.
    let found: i64 = conn
        .query_row(
            "SELECT count(*) FROM fts_index WHERE fts_index MATCH 'hello'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(found, 1);
}

#[test]
fn a_second_run_changes_nothing() {
    let mut conn = conn();
    let old = events("dav", CAL);
    add_scope(&conn, &old, "dav", 4, Some("c"));
    let key = format!("{CAL}a+b.ics");
    add_object(
        &conn,
        &old,
        &key,
        &serde_json::to_string(&event(&key, CAL, true)).unwrap(),
    );
    step(&mut conn);
    let once = all_rows(&conn);
    step(&mut conn);
    assert_eq!(all_rows(&conn), once);
}

#[test]
fn what_cannot_be_read_keeps_its_text_and_the_step_goes_on() {
    let mut conn = conn();
    let old = events("dav", CAL);
    add_scope(&conn, &old, "dav", 1, None);
    // A payload that is no event, and an id the rule refuses (no leading slash, no scheme).
    let key = format!("{CAL}a+b.ics");
    add_object(&conn, &old, &key, "{not json");
    add_object(&conn, &old, "opaque-id", "{}");
    step(&mut conn);
    assert_eq!(
        keys(&conn, "object", "provider_key"),
        [format!("{CAL_CANON}a%2Bb.ics"), "opaque-id".to_owned()]
    );
    assert!(keys(&conn, "object", "payload").contains(&"{not json".to_owned()));
}

#[test]
fn a_card_and_the_address_book_it_names_move_together() {
    let mut conn = conn();
    let book = "/dav/card/carol%40test.local/default/";
    let old = scope("CardDavAddressBook", "address_book", "dav", book);
    add_scope(&conn, &old, "dav", 1, Some("c"));
    let key = format!("{book}ann+lee.vcf");
    add_object(
        &conn,
        &old,
        &key,
        &serde_json::to_string(&card(&key, book)).unwrap(),
    );
    step(&mut conn);
    let stored: ContactCard = serde_json::from_str(&keys(&conn, "object", "payload")[0]).unwrap();
    assert_eq!(
        stored.id.as_str(),
        "/dav/card/carol@test.local/default/ann%2Blee.vcf"
    );
    assert_eq!(
        stored.address_books.iter().next().unwrap().as_str(),
        "/dav/card/carol@test.local/default/"
    );
    assert_eq!(
        keys(&conn, "sync_scope", "scope_key"),
        [scope(
            "CardDavAddressBook",
            "address_book",
            "dav",
            "/dav/card/carol@test.local/default/"
        )]
    );
}

#[test]
fn rows_already_canonical_are_read_and_never_written() {
    let mut conn = conn();
    let old = events("dav", CAL_CANON);
    add_scope(&conn, &old, "dav", 1, None);
    // Many occurrences under canonical keys, and two that have to move.
    let tx = conn.transaction().unwrap();
    for n in 0..3000 {
        tx.execute(
            "INSERT INTO event_occurrence (scope_key, event, start_utc, end_utc, recurrence_id)
             VALUES (?1, ?2, ?3, 'e', '')",
            (&old, format!("{CAL_CANON}e{n}.ics"), format!("s{n:05}")),
        )
        .unwrap();
    }
    for n in 0..2 {
        tx.execute(
            "INSERT INTO event_occurrence (scope_key, event, start_utc, end_utc, recurrence_id)
             VALUES (?1, ?2, 's', 'e', '')",
            (&old, format!("{CAL_CANON}m{n}+.ics")),
        )
        .unwrap();
    }
    tx.commit().unwrap();
    conn.execute_batch(
        "CREATE TEMP TABLE touched (event TEXT);
         CREATE TEMP TRIGGER touched_u AFTER UPDATE ON event_occurrence
           BEGIN INSERT INTO touched VALUES (OLD.event); END;
         CREATE TEMP TRIGGER touched_d AFTER DELETE ON event_occurrence
           BEGIN INSERT INTO touched VALUES (OLD.event); END;",
    )
    .unwrap();
    step(&mut conn);
    let touched = keys(&conn, "touched", "event");
    assert_eq!(touched.len(), 2, "{touched:?}");
    assert!(touched.iter().all(|event| event.contains('m')));
    assert_eq!(keys(&conn, "event_occurrence", "event").len(), 3002);
}
