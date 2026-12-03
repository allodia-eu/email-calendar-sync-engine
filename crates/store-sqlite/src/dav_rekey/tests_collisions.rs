//! Two rows that meet under one canonical key: which stays, and what goes with the other.

use engine_core::time::UtcDateTime;

use super::tests::{add_object, add_scope, conn, event, events, keys, step};

const CAL: &str = "/dav/cal/carol%40test.local/default/";
const CAL_CANON: &str = "/dav/cal/carol@test.local/default/";
const LISTED: &str = "/dav/cal/carol%40test.local/default/a+b.ics";
const MINTED: &str = "/dav/cal/carol@test.local/default/a%2Bb.ics";

/// An event row under `id`, with an fts row beside it, so what goes with a dropped row shows.
fn put(conn: &rusqlite::Connection, scope: &str, id: &str, listed: bool, updated: Option<&str>) {
    let mut event = event(id, CAL, listed);
    event.updated = updated.map(|u| u.parse::<UtcDateTime>().unwrap());
    add_object(conn, scope, id, &serde_json::to_string(&event).unwrap());
    conn.execute(
        "INSERT INTO fts_doc (scope_key, provider_key, subject) VALUES (?1, ?2, ?3)",
        (scope, id, id),
    )
    .unwrap();
}

fn survivor(conn: &rusqlite::Connection) -> (String, String) {
    assert_eq!(keys(conn, "object", "provider_key"), [MINTED]);
    // Its derived row is the survivor's own: the subject says which row it came from.
    (
        keys(conn, "object", "payload").remove(0),
        keys(conn, "fts_doc", "subject").remove(0),
    )
}

fn world(listed: (bool, Option<&str>), minted: (bool, Option<&str>)) -> rusqlite::Connection {
    let conn = conn();
    let old = events("dav", CAL);
    add_scope(&conn, &old, "dav", 1, Some("c"));
    put(&conn, &old, LISTED, listed.0, listed.1);
    put(&conn, &old, MINTED, minted.0, minted.1);
    conn
}

#[test]
fn a_listings_body_and_etag_beat_a_write_receipt_whatever_the_spelling() {
    // The receipt is the one already canonical; the listing's row is the one that moves.
    let mut conn = world((true, None), (false, Some("2026-09-01T00:00:00Z")));
    step(&mut conn);
    let (payload, subject) = survivor(&conn);
    assert!(
        payload.contains("BEGIN:VCALENDAR"),
        "the receipt row stayed"
    );
    assert_eq!(subject, LISTED, "the receipt's derived rows stayed");
}

#[test]
fn of_two_listings_the_later_update_stays() {
    let mut conn = world(
        (true, Some("2026-09-01T00:00:00Z")),
        (true, Some("2026-08-01T00:00:00Z")),
    );
    step(&mut conn);
    assert_eq!(survivor(&conn).1, LISTED);
    let mut conn = world(
        (true, Some("2026-08-01T00:00:00Z")),
        (true, Some("2026-09-01T00:00:00Z")),
    );
    step(&mut conn);
    assert_eq!(survivor(&conn).1, MINTED);
}

#[test]
fn of_two_alike_the_one_already_canonical_stays() {
    let mut conn = world((false, None), (false, None));
    step(&mut conn);
    assert_eq!(survivor(&conn).1, MINTED);
}

#[test]
fn a_dropped_row_takes_every_derived_row_with_it() {
    let mut conn = world((true, None), (false, None));
    let old = events("dav", CAL);
    for key in [LISTED, MINTED] {
        conn.execute(
            "INSERT INTO event_index (scope_key, provider_key, has_conference) VALUES (?1, ?2, 0)",
            (&old, key),
        )
        .unwrap();
        conn.execute("INSERT INTO event_participant (scope_key, provider_key, role, addr, partstat) VALUES (?1, ?2, 'attendee', 'a@example.com', 'x')", (&old, key)).unwrap();
        conn.execute("INSERT INTO embedding (scope_key, provider_key, chunk_ix, model, dim, vector) VALUES (?1, ?2, 0, 'm', 1, x'00')", (&old, key)).unwrap();
        conn.execute("INSERT INTO membership (scope_key, provider_key, kind, value) VALUES (?1, ?2, 'calendar', ?3)", (&old, key, CAL)).unwrap();
        conn.execute("INSERT INTO event_occurrence (scope_key, event, start_utc, end_utc, recurrence_id) VALUES (?1, ?2, 's', 'e', '')", (&old, key)).unwrap();
    }
    step(&mut conn);
    for (table, column) in [
        ("event_index", "provider_key"),
        ("event_participant", "provider_key"),
        ("embedding", "provider_key"),
        ("membership", "provider_key"),
        ("event_occurrence", "event"),
    ] {
        assert_eq!(keys(&conn, table, column), [MINTED], "{table}");
    }
}

#[test]
fn two_scopes_that_meet_keep_the_cursor_and_never_lower_the_token() {
    let mut conn = conn();
    let (a, b) = (events("dav", CAL), events("dav", CAL_CANON));
    add_scope(&conn, &a, "dav", 9, None);
    add_scope(&conn, &b, "dav", 4, Some("kept"));
    add_object(&conn, &a, "/dav/cal/carol%40test.local/default/x.ics", "{}");
    add_object(&conn, &b, "/dav/cal/carol@test.local/default/y.ics", "{}");
    step(&mut conn);
    assert_eq!(
        keys(&conn, "sync_scope", "scope_key"),
        std::slice::from_ref(&b)
    );
    assert_eq!(keys(&conn, "sync_scope", "cursor"), ["kept"]);
    assert_eq!(keys(&conn, "sync_scope", "token"), ["Integer(9)"]);
    assert_eq!(keys(&conn, "object", "scope_key"), [b.clone(), b]);
}

#[test]
fn a_photo_fetched_later_stays_and_a_recorded_absence_does_not() {
    let mut conn = conn();
    add_scope(&conn, &events("dav", CAL), "dav", 1, None);
    let photo = |contact: &str, fetched: &str, missing: i64| {
        conn.execute(
            "INSERT INTO contact_photo (account, contact, resource, fingerprint, content_hash,
                                        fetched_at, missing)
             VALUES ('dav', ?1, 'photo', ?1, 'h', ?2, ?3)",
            (contact, fetched, missing),
        )
        .unwrap();
    };
    photo("/b/a+b.vcf", "2026-02-01T00:00:00.000000000Z", 0);
    photo("/b/a%2Bb.vcf", "2026-03-01T00:00:00.000000000Z", 1);
    step(&mut conn);
    assert_eq!(keys(&conn, "contact_photo", "contact"), ["/b/a%2Bb.vcf"]);
    assert_eq!(
        keys(&conn, "contact_photo", "missing"),
        ["Integer(0)"],
        "the photo stayed"
    );
}

#[test]
fn a_person_whose_two_sources_meet_keeps_one() {
    let mut conn = conn();
    add_scope(
        &conn,
        "{\"CardDavAddressBookList\":{\"account\":\"dav\"}}",
        "dav",
        1,
        None,
    );
    for contact in ["/b/a+b.vcf", "/b/a%2Bb.vcf"] {
        conn.execute(
            "INSERT INTO person_source (person_id, account, contact) VALUES (1, 'dav', ?1)",
            [contact],
        )
        .unwrap();
    }
    step(&mut conn);
    assert_eq!(keys(&conn, "person_source", "contact"), ["/b/a%2Bb.vcf"]);
}

#[test]
fn two_listings_of_one_collection_keep_the_one_with_a_tag() {
    use engine_core::{
        calendar::Calendar,
        contact::{AddressBook, ContactSourceClass},
        ids::{AddressBookId, CalendarId},
    };
    let mut conn = conn();
    let list = "{\"DavCollectionList\":{\"account\":\"dav\"}}";
    let books = "{\"CardDavAddressBookList\":{\"account\":\"dav\"}}";
    add_scope(&conn, list, "dav", 1, None);
    add_scope(&conn, books, "dav", 1, None);
    for (id, tagged) in [(CAL, false), (CAL_CANON, true)] {
        let mut calendar = Calendar::new(CalendarId::try_from(id).unwrap(), "Work");
        calendar.revisions.etag = tagged.then(|| engine_core::version::ETag::new("\"t\""));
        add_object(&conn, list, id, &serde_json::to_string(&calendar).unwrap());
    }
    let book = |id: &str, tagged: bool| {
        let mut book = AddressBook::new(
            AddressBookId::try_from(id).unwrap(),
            "People",
            ContactSourceClass::Personal,
        );
        book.revisions.etag = tagged.then(|| engine_core::version::ETag::new("\"t\""));
        serde_json::to_string(&book).unwrap()
    };
    add_object(&conn, books, "/b%40x/", &book("/b%40x/", true));
    add_object(&conn, books, "/b@x/", &book("/b@x/", false));
    step(&mut conn);
    assert_eq!(keys(&conn, "object", "provider_key"), ["/b@x/", CAL_CANON]);
    let payloads = keys(&conn, "object", "payload");
    assert!(
        payloads.iter().all(|p| !p.contains("\"etag\":null")),
        "{payloads:?}"
    );
}

#[test]
fn an_orphan_row_under_the_canonical_scope_takes_part_in_the_merge() {
    // The canonical scope has no scope row, so the plan does not list it, but a row under it
    // meets the one that moves there.
    let mut conn = conn();
    let planned = events("dav", CAL);
    let orphan_scope = events("dav", CAL_CANON);
    add_scope(&conn, &planned, "dav", 1, Some("c"));
    put(&conn, &planned, LISTED, true, None);
    put(&conn, &orphan_scope, MINTED, false, None);
    step(&mut conn);
    assert_eq!(keys(&conn, "object", "provider_key"), [MINTED]);
    assert_eq!(keys(&conn, "object", "scope_key"), [orphan_scope]);
    assert_eq!(
        keys(&conn, "fts_doc", "subject"),
        [LISTED],
        "the listing's rows stayed"
    );
}

#[test]
fn a_receipts_newer_etag_goes_onto_the_listings_body() {
    let mut conn = conn();
    let old = events("dav", CAL);
    add_scope(&conn, &old, "dav", 1, Some("c"));
    put(&conn, &old, LISTED, true, Some("2026-08-01T00:00:00Z"));
    let mut receipt = event(MINTED, CAL, false);
    receipt.revisions.etag = Some(engine_core::version::ETag::new("\"newer\""));
    receipt.updated = Some("2026-09-01T00:00:00Z".parse().unwrap());
    add_object(
        &conn,
        &old,
        MINTED,
        &serde_json::to_string(&receipt).unwrap(),
    );
    step(&mut conn);
    let kept: engine_core::calendar::Event =
        serde_json::from_str(&keys(&conn, "object", "payload")[0]).unwrap();
    assert!(kept.raw_ical.is_some(), "the listing's body stayed");
    assert_eq!(kept.revisions.etag.unwrap().as_str(), "\"newer\"");

    // An older receipt does not.
    let mut conn = conn_with_listing_and_receipt("2026-07-01T00:00:00Z");
    step(&mut conn);
    let kept: engine_core::calendar::Event =
        serde_json::from_str(&keys(&conn, "object", "payload")[0]).unwrap();
    assert_eq!(kept.revisions.etag.unwrap().as_str(), "\"e\"");
}

fn conn_with_listing_and_receipt(receipt_updated: &str) -> rusqlite::Connection {
    let conn = conn();
    let old = events("dav", CAL);
    add_scope(&conn, &old, "dav", 1, Some("c"));
    put(&conn, &old, LISTED, true, Some("2026-08-01T00:00:00Z"));
    let mut receipt = event(MINTED, CAL, false);
    receipt.revisions.etag = Some(engine_core::version::ETag::new("\"older\""));
    receipt.updated = Some(receipt_updated.parse().unwrap());
    add_object(
        &conn,
        &old,
        MINTED,
        &serde_json::to_string(&receipt).unwrap(),
    );
    conn
}
