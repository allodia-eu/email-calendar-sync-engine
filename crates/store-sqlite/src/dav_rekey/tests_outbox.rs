//! The queued writes of a DAV account, kind by kind.

use engine_core::{
    ids::{AddressBookId, CalendarId, ContactId, EventId, Uid},
    time::{CalendarDateTime, LocalDateTime, UtcDateTime},
};
use engine_provider::{EventDeletion, EventDraft, EventEdit, EventPatch, PatchTarget};
use rusqlite::Connection;
use serde_json::{Value, json};

use super::tests::{add_object, add_scope, card, conn, event, events, keys, step};
use crate::convert;

const CAL: &str = "/dav/cal/carol%40test.local/default/";
const CAL_CANON: &str = "/dav/cal/carol@test.local/default/";
const BOOK: &str = "/dav/card/carol%40test.local/default/";
const LISTED: &str = "/dav/cal/carol%40test.local/default/a+b.ics";
const MINTED: &str = "/dav/cal/carol@test.local/default/a%2Bb.ics";

fn op(
    conn: &Connection,
    account: &str,
    key: &str,
    kind: Option<&str>,
    resource: &str,
    payload: &Value,
) {
    conn.execute(
        "INSERT INTO pending_op (account, idempotency_key, resource_key, depends_on, state, token, kind)
         VALUES (?1, ?2, ?3, '[]', 'Pending', 0, ?4)",
        (account, key, resource, kind),
    )
    .unwrap();
    conn.execute(
        "INSERT INTO pending_op_payload (op_id, payload) VALUES (last_insert_rowid(), ?1)",
        [payload.to_string()],
    )
    .unwrap();
}

fn payloads(conn: &Connection) -> Vec<Value> {
    keys(conn, "pending_op_payload", "payload")
        .iter()
        .map(|p| serde_json::from_str(p).unwrap())
        .collect()
}

fn dav(conn: &Connection) {
    add_scope(conn, &events("dav", CAL), "dav", 1, None);
}

fn now() -> UtcDateTime {
    "2026-07-02T00:00:00Z".parse().unwrap()
}

#[test]
fn every_calendar_verb_names_the_canonical_event() {
    let mut conn = conn();
    dav(&conn);
    let base = event(LISTED, CAL, true);
    let edit = EventEdit::new(&base, PatchTarget::Series, EventPatch::new(now()));
    let start = CalendarDateTime::Floating("2026-08-03T09:30:00".parse::<LocalDateTime>().unwrap());
    let draft = EventDraft::new(
        CalendarId::try_from(CAL).unwrap(),
        Uid::new("n@example.com").unwrap(),
        "New",
        start.clone(),
        start,
        now(),
    );
    let write = engine_provider::EventWrite::replacing(
        &base,
        engine_core::raw::RawIcal::new("BEGIN:VCALENDAR"),
    );
    let delete = EventDeletion::of(&base);
    let rsvp = engine_provider::EventRsvp::to(
        &base,
        "me@example.com",
        engine_provider::RsvpResponse::Accepted,
    );
    for (kind, payload) in [
        ("CalendarRsvp", serde_json::to_value(&rsvp).unwrap()),
        ("CalendarPatch", serde_json::to_value(&edit).unwrap()),
        ("CalendarCreate", serde_json::to_value(&draft).unwrap()),
        ("CalendarDocument", serde_json::to_value(&write).unwrap()),
        ("CalendarDelete", serde_json::to_value(&delete).unwrap()),
    ] {
        op(
            &conn,
            "dav",
            kind,
            Some(kind),
            "event:uid@example.com",
            &payload,
        );
    }
    step(&mut conn);
    let after = payloads(&conn);
    let text = serde_json::to_string(&after).unwrap();
    assert!(!text.contains(LISTED) && !text.contains(CAL), "{text}");
    assert_eq!(text.matches(MINTED).count(), 4, "{text}");
    assert_eq!(
        text.matches(&format!("\"{CAL_CANON}\"")).count(),
        1,
        "{text}"
    );
    // `event:<uid>` names a UID.
    assert_eq!(
        keys(&conn, "pending_op", "resource_key"),
        ["event:uid@example.com"; 5]
    );
}

#[test]
fn the_contact_verbs_and_their_resources_follow_the_card() {
    let mut conn = conn();
    dav(&conn);
    let draft = engine_core::contact::ContactDraft {
        address_book: AddressBookId::try_from(BOOK).unwrap(),
        card: card("/dav/card/carol%40test.local/default/a+b.vcf", BOOK),
    };
    let id = ContactId::try_from("/dav/card/carol%40test.local/default/a+b.vcf").unwrap();
    op(
        &conn,
        "dav",
        "c",
        Some("ContactCreate"),
        &format!("contact-create:{BOOK}"),
        &serde_json::to_value(&draft).unwrap(),
    );
    op(
        &conn,
        "dav",
        "p",
        Some("ContactPatch"),
        &format!("contact:{id}"),
        &json!({}),
    );
    op(
        &conn,
        "dav",
        "d",
        Some("ContactDelete"),
        &format!("contact:{id}"),
        &serde_json::to_value(&id).unwrap(),
    );
    step(&mut conn);
    let canonical = "/dav/card/carol@test.local/default/a%2Bb.vcf";
    let book = "/dav/card/carol@test.local/default/";
    assert_eq!(
        keys(&conn, "pending_op", "resource_key"),
        [
            format!("contact-create:{book}"),
            format!("contact:{canonical}"),
            format!("contact:{canonical}")
        ]
    );
    let text = serde_json::to_string(&payloads(&conn)).unwrap();
    assert!(!text.contains("%40") && !text.contains("a+b"), "{text}");
}

#[test]
fn a_kind_with_no_href_and_a_row_with_no_kind_are_left_alone() {
    let mut conn = conn();
    dav(&conn);
    let payload = json!({"event": LISTED, "note": CAL});
    op(&conn, "dav", "m", Some("MailEdit"), "mail:x", &payload);
    op(&conn, "dav", "n", None, "contact:/a+b.vcf", &payload);
    op(
        &conn,
        "other",
        "o",
        Some("CalendarDelete"),
        "event:u",
        &payload,
    );
    step(&mut conn);
    assert!(payloads(&conn).iter().all(|p| *p == payload));
    assert!(keys(&conn, "pending_op", "resource_key").contains(&"contact:/a+b.vcf".to_owned()));
}

#[test]
fn a_token_the_caller_minted_and_the_ops_it_waits_for_stay_as_they_were() {
    let mut conn = conn();
    dav(&conn);
    let key = format!("patch-{LISTED}");
    let id = ContactId::try_from("/a+b.vcf").unwrap();
    op(
        &conn,
        "dav",
        &key,
        Some("ContactDelete"),
        "contact:/a+b.vcf",
        &serde_json::to_value(&id).unwrap(),
    );
    conn.execute("UPDATE pending_op SET depends_on = '[7]'", [])
        .unwrap();
    step(&mut conn);
    assert_eq!(keys(&conn, "pending_op", "idempotency_key"), [key]);
    assert_eq!(keys(&conn, "pending_op", "depends_on"), ["[7]"]);
    assert_eq!(
        keys(&conn, "pending_op", "resource_key"),
        ["contact:/a%2Bb.vcf"]
    );
}

#[test]
fn an_op_that_named_the_dropped_row_names_the_survivor() {
    let mut conn = conn();
    dav(&conn);
    let old = events("dav", CAL);
    add_object(
        &conn,
        &old,
        LISTED,
        &serde_json::to_string(&event(LISTED, CAL, true)).unwrap(),
    );
    add_object(
        &conn,
        &old,
        MINTED,
        &serde_json::to_string(&event(MINTED, CAL, false)).unwrap(),
    );
    // Queued against the receipt's row, which is the one that is dropped.
    let edit = EventEdit::new(
        &event(MINTED, CAL, false),
        PatchTarget::Series,
        EventPatch::new(now()),
    );
    op(
        &conn,
        "dav",
        "e",
        Some("CalendarPatch"),
        "event:uid@example.com",
        &serde_json::to_value(&edit).unwrap(),
    );
    // And against the listing's, which moves.
    let edit = EventEdit::new(
        &event(LISTED, CAL, true),
        PatchTarget::Series,
        EventPatch::new(now()),
    );
    op(
        &conn,
        "dav",
        "f",
        Some("CalendarPatch"),
        "event:uid@example.com",
        &serde_json::to_value(&edit).unwrap(),
    );
    step(&mut conn);
    let held = keys(&conn, "object", "provider_key");
    assert_eq!(held, [MINTED]);
    for payload in payloads(&conn) {
        assert_eq!(payload["event"], MINTED);
        let id = EventId::try_from(payload["event"].as_str().unwrap()).unwrap();
        assert!(held.contains(&id.as_str().to_owned()));
    }
}

#[test]
fn a_settled_op_has_no_payload_and_its_resource_is_still_rewritten() {
    let mut conn = conn();
    dav(&conn);
    conn.execute(
        "INSERT INTO pending_op (account, idempotency_key, resource_key, depends_on, state, token, kind)
         VALUES ('dav', 'k', 'contact:/a+b.vcf', '[]', 'Succeeded', 0, ?1)",
        [convert::kind_to_text(engine_core::write::PendingOpKind::ContactDelete)],
    )
    .unwrap();
    step(&mut conn);
    assert_eq!(
        keys(&conn, "pending_op", "resource_key"),
        ["contact:/a%2Bb.vcf"]
    );
}

#[test]
fn a_person_of_two_accounts_changes_only_the_dav_source() {
    let mut conn = conn();
    dav(&conn);
    let person = json!({
        "id": 1, "display_name": null,
        "sources": [
            {"account": "dav", "contact": "/b/a+b.vcf"},
            {"account": "google", "contact": "/g/a+b.vcf"},
        ],
        "kinds": [], "names": [], "emails": [], "phones": [], "organizations": [], "titles": [],
        "is_saved": true, "is_writable": true,
    });
    conn.execute(
        "INSERT INTO person (id, ordinal, display_name, payload) VALUES (1, 0, NULL, ?1)",
        [person.to_string()],
    )
    .unwrap();
    for (account, contact) in [("dav", "/b/a+b.vcf"), ("google", "/g/a+b.vcf")] {
        conn.execute(
            "INSERT INTO person_source (person_id, account, contact) VALUES (1, ?1, ?2)",
            (account, contact),
        )
        .unwrap();
    }
    step(&mut conn);
    let stored: Value = serde_json::from_str(&keys(&conn, "person", "payload")[0]).unwrap();
    let contacts: Vec<&str> = stored["sources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["contact"].as_str().unwrap())
        .collect();
    assert_eq!(contacts, ["/b/a%2Bb.vcf", "/g/a+b.vcf"]);
    assert_eq!(
        keys(&conn, "person_source", "contact"),
        ["/b/a%2Bb.vcf", "/g/a+b.vcf"]
    );
}

#[test]
fn an_in_flight_op_keeps_its_lease_and_token() {
    let mut conn = conn();
    dav(&conn);
    let id = ContactId::try_from("/a+b.vcf").unwrap();
    op(
        &conn,
        "dav",
        "k",
        Some("ContactDelete"),
        "contact:/a+b.vcf",
        &serde_json::to_value(&id).unwrap(),
    );
    conn.execute(
        "UPDATE pending_op SET state = 'InFlight', token = 7, lease_expiry = '2026-07-01T00:00:00.000000000Z', attempts = 2",
        [],
    )
    .unwrap();
    step(&mut conn);
    let row: (String, i64, String, i64) = conn
        .query_row(
            "SELECT state, token, lease_expiry, attempts FROM pending_op",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(
        row,
        (
            "InFlight".into(),
            7,
            "2026-07-01T00:00:00.000000000Z".into(),
            2
        )
    );
    assert_eq!(
        keys(&conn, "pending_op", "resource_key"),
        ["contact:/a%2Bb.vcf"]
    );
}
