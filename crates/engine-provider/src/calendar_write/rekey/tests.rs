//! The sentinel test: each request type holds a distinct, recognisable id in every id field, and
//! re-keying must change every one.

use engine_core::{
    calendar::Event,
    dav_href::RekeyIds,
    ids::{CalendarId, EventId, Uid},
    membership::Memberships,
    time::{CalendarDateTime, LocalDateTime, TimeZoneId, UtcDateTime},
};
use serde::Serialize;

use super::*;
use crate::{EventPatch, PatchTarget, RsvpResponse};

fn event_id() -> EventId {
    EventId::try_from("/sentinel/event%2b.ics").unwrap()
}

fn calendar_id() -> CalendarId {
    CalendarId::try_from("/sentinel/calendar/").unwrap()
}

fn start() -> CalendarDateTime {
    CalendarDateTime::Zoned {
        local: "2026-08-03T09:30:00".parse::<LocalDateTime>().unwrap(),
        zone: TimeZoneId::iana("Europe/Amsterdam").unwrap(),
    }
}

fn stamp() -> UtcDateTime {
    "2026-07-14T10:00:00Z".parse().unwrap()
}

fn base() -> Event {
    Event::new(
        event_id(),
        Uid::new("sentinel@example.com").unwrap(),
        Memberships::of_one(calendar_id()),
        start(),
    )
}

/// Asserts that re-keying `value` changes exactly the `sentinels`, each present before as a whole
/// JSON string and replaced by `<sentinel>~k` after.
fn changes_each<T: RekeyIds + Serialize>(mut value: T, sentinels: &[&str]) {
    let before = serde_json::to_string(&value).unwrap();
    for sentinel in sentinels {
        assert!(
            before.contains(&format!("\"{sentinel}\"")),
            "{sentinel} missing before"
        );
    }
    value.rekey_ids(&mut |id| format!("{id}~k"));
    let after = serde_json::to_string(&value).unwrap();
    for sentinel in sentinels {
        assert!(
            !after.contains(&format!("\"{sentinel}\"")),
            "{sentinel} kept"
        );
        assert!(
            after.contains(&format!("\"{sentinel}~k\"")),
            "{sentinel} not rekeyed"
        );
    }
    assert_eq!(
        after.matches("~k").count(),
        sentinels.len(),
        "something else changed"
    );
}

#[test]
fn a_draft_rekeys_its_calendar() {
    let draft = EventDraft::new(
        calendar_id(),
        Uid::new("sentinel@example.com").unwrap(),
        "title",
        start(),
        start(),
        stamp(),
    );
    changes_each(draft, &["/sentinel/calendar/"]);
}

#[test]
fn a_document_write_rekeys_its_event() {
    let write = EventWrite::unconditional(
        event_id(),
        Uid::new("sentinel@example.com").unwrap(),
        engine_core::raw::RawIcal::new("BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n"),
    );
    changes_each(write, &["/sentinel/event%2b.ics"]);
}

#[test]
fn an_edit_an_rsvp_and_a_delete_rekey_their_event() {
    let event = base();
    changes_each(
        EventEdit::new(&event, PatchTarget::Series, EventPatch::new(stamp())),
        &["/sentinel/event%2b.ics"],
    );
    changes_each(
        EventRsvp::to(&event, "me@example.com", RsvpResponse::Accepted),
        &["/sentinel/event%2b.ics"],
    );
    changes_each(EventDeletion::of(&event), &["/sentinel/event%2b.ics"]);
    changes_each(
        EventDeletion::unconditional(event_id(), event.uid.clone()),
        &["/sentinel/event%2b.ics"],
    );
}

#[test]
fn respelling_leaves_a_canonical_request_as_it_is() {
    let mut deletion = EventDeletion::of(&Event::new(
        EventId::try_from("/c/a%2Bb.ics").unwrap(),
        Uid::new("u@example.com").unwrap(),
        Memberships::of_one(CalendarId::try_from("/c/").unwrap()),
        start(),
    ));
    let before = deletion.clone();
    deletion.respell_ids();
    assert_eq!(deletion, before);
}

#[test]
fn a_queued_payload_is_respelled_as_the_type_its_kind_names() {
    use engine_core::{ids::ContactId, write::PendingOpKind as Kind};
    let deletion = serde_json::to_string(&EventDeletion::of(&base())).unwrap();
    let respelled = respell_pending_payload(Kind::CalendarDelete, &deletion).unwrap();
    assert!(respelled.contains("/sentinel/event%2B.ics"), "{respelled}");
    // A contact kind goes through engine-core's list; a mail kind and a kind of another type
    // name no href; a payload that is not the kind's type is left alone.
    let contact = serde_json::to_string(&ContactId::try_from("/b/a+b.vcf").unwrap()).unwrap();
    assert_eq!(
        respell_pending_payload(Kind::ContactDelete, &contact).unwrap(),
        "\"/b/a%2Bb.vcf\""
    );
    assert_eq!(respell_pending_payload(Kind::MailEdit, &deletion), None);
    assert_eq!(respell_pending_payload(Kind::CalendarPatch, "{}"), None);
}
