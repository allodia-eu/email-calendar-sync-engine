//! The sentinel test for `RekeyIds`: each type holds a distinct, recognisable id in every id
//! field, and re-keying must change every one and nothing else.

use std::collections::BTreeSet;

use serde::Serialize;

use super::RekeyIds;
use crate::{
    calendar::Event,
    contact::{AddressBook, ContactCard, ContactDraft, ContactPatch, ContactSourceClass},
    ids::{
        AccountId, AddressBookId, CalendarId, ContactId, DavCollectionId, EventId, PersonId, Uid,
    },
    membership::Memberships,
    people::{Person, PersonSource, PersonSourceId, SourcedValue},
    sync::SyncScope,
    time::{CalendarDateTime, LocalDateTime},
};

/// Asserts that re-keying `value` changes exactly the `sentinels`, each present before as a whole
/// JSON string and replaced by `<sentinel>~k` after, `occurrences` of them in all.
fn changes_each<T: RekeyIds + Serialize>(mut value: T, sentinels: &[&str], occurrences: usize) {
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
        occurrences,
        "something else changed"
    );
}

fn start() -> CalendarDateTime {
    CalendarDateTime::Floating("2026-08-03T09:30:00".parse::<LocalDateTime>().unwrap())
}

fn account() -> AccountId {
    AccountId::try_from("account-1").unwrap()
}

fn source(contact: &str) -> PersonSourceId {
    PersonSourceId::new(account(), ContactId::try_from(contact).unwrap())
}

#[test]
fn every_id_type_rekeys_and_an_empty_result_keeps_the_id() {
    macro_rules! check {
        ($($name:ident),+) => {$(
            let mut id = crate::ids::$name::try_from("/sentinel/x").unwrap();
            id.rekey_ids(&mut |old| format!("{old}~k"));
            assert_eq!(id.as_str(), "/sentinel/x~k");
            id.rekey_ids(&mut |_| String::new());
            assert_eq!(id.as_str(), "/sentinel/x~k");
        )+};
    }
    check!(
        EventId,
        CalendarId,
        ContactId,
        AddressBookId,
        DavCollectionId,
        SharedAccountId
    );
}

#[test]
fn an_event_rekeys_its_id_and_every_calendar() {
    let calendars = Memberships::new([
        CalendarId::try_from("/sentinel/calendar-a/").unwrap(),
        CalendarId::try_from("/sentinel/calendar-b/").unwrap(),
    ])
    .unwrap();
    let event = Event::new(
        EventId::try_from("/sentinel/event.ics").unwrap(),
        Uid::new("sentinel@example.com").unwrap(),
        calendars,
        start(),
    );
    changes_each(
        event,
        &[
            "/sentinel/event.ics",
            "/sentinel/calendar-a/",
            "/sentinel/calendar-b/",
        ],
        3,
    );
}

#[test]
fn two_memberships_that_meet_become_one() {
    let mut calendars = Memberships::new([
        CalendarId::try_from("/c/a%2bb/").unwrap(),
        CalendarId::try_from("/c/a%2Bb/").unwrap(),
    ])
    .unwrap();
    calendars.respell_ids();
    assert_eq!(calendars.len().get(), 1);
    assert!(calendars.contains(&CalendarId::try_from("/c/a%2Bb/").unwrap()));
}

#[test]
fn a_contact_card_rekeys_its_id_and_every_address_book() {
    let books = Memberships::new([
        AddressBookId::try_from("/sentinel/book-a/").unwrap(),
        AddressBookId::try_from("/sentinel/book-b/").unwrap(),
    ])
    .unwrap();
    let card = ContactCard::new(ContactId::try_from("/sentinel/card.vcf").unwrap(), books);
    changes_each(
        card,
        &[
            "/sentinel/card.vcf",
            "/sentinel/book-a/",
            "/sentinel/book-b/",
        ],
        3,
    );
}

#[test]
fn a_contact_draft_rekeys_its_book_and_the_card_it_holds() {
    let mut card = ContactCard::new(
        ContactId::try_from("/sentinel/card.vcf").unwrap(),
        Memberships::of_one(AddressBookId::try_from("/sentinel/card-book/").unwrap()),
    );
    card.uid = Some(Uid::new("sentinel@example.com").unwrap());
    let draft = ContactDraft {
        address_book: AddressBookId::try_from("/sentinel/draft-book/").unwrap(),
        card,
    };
    changes_each(
        draft,
        &[
            "/sentinel/draft-book/",
            "/sentinel/card.vcf",
            "/sentinel/card-book/",
        ],
        3,
    );
}

#[test]
fn a_contact_patch_holds_no_id() {
    let mut patch = ContactPatch::default();
    let before = patch.clone();
    patch.rekey_ids(&mut |id| format!("{id}~k"));
    assert_eq!(patch, before);
}

#[test]
fn a_calendar_and_an_address_book_rekey_their_id() {
    changes_each(
        crate::calendar::Calendar::new(CalendarId::try_from("/sentinel/calendar/").unwrap(), "n"),
        &["/sentinel/calendar/"],
        1,
    );
    changes_each(
        AddressBook::new(
            AddressBookId::try_from("/sentinel/book/").unwrap(),
            "n",
            ContactSourceClass::Personal,
        ),
        &["/sentinel/book/"],
        1,
    );
}

#[test]
fn a_person_rekeys_every_source_it_names() {
    let sourced = |value: &str, contact: &str| SourcedValue {
        value: value.to_owned(),
        sources: BTreeSet::from([source(contact)]),
    };
    let person = Person {
        id: PersonId::new(1).unwrap(),
        display_name: None,
        sources: BTreeSet::from([source("/sentinel/s-person")]),
        kinds: BTreeSet::new(),
        names: vec![sourced("n", "/sentinel/s-name")],
        emails: Vec::new(),
        phones: vec![sourced("p", "/sentinel/s-phone")],
        organizations: vec![sourced("o", "/sentinel/s-org")],
        titles: vec![sourced("t", "/sentinel/s-title")],
        is_saved: false,
        is_writable: false,
    };
    changes_each(
        person,
        &[
            "/sentinel/s-person",
            "/sentinel/s-name",
            "/sentinel/s-phone",
            "/sentinel/s-org",
            "/sentinel/s-title",
        ],
        5,
    );
}

#[test]
fn a_person_source_rekeys_its_id_and_its_card() {
    let card = ContactCard::new(
        ContactId::try_from("/sentinel/card.vcf").unwrap(),
        Memberships::of_one(AddressBookId::try_from("/sentinel/book/").unwrap()),
    );
    let mut person_source = PersonSource::new(account(), card, ContactSourceClass::Personal, true);
    person_source.id = source("/sentinel/card.vcf");
    changes_each(person_source, &["/sentinel/card.vcf", "/sentinel/book/"], 3);
}

#[test]
fn only_the_dav_scopes_rekey() {
    changes_each(
        SyncScope::DavCollection {
            account: account(),
            collection: DavCollectionId::try_from("/sentinel/calendar/").unwrap(),
        },
        &["/sentinel/calendar/"],
        1,
    );
    changes_each(
        SyncScope::CardDavAddressBook {
            account: account(),
            address_book: AddressBookId::try_from("/sentinel/book/").unwrap(),
        },
        &["/sentinel/book/"],
        1,
    );
    for scope in [
        SyncScope::DavCollectionList { account: account() },
        SyncScope::CardDavAddressBookList { account: account() },
        SyncScope::GraphCalendar {
            account: account(),
            calendar: CalendarId::try_from("/sentinel/graph/").unwrap(),
        },
        SyncScope::GraphContacts {
            account: account(),
            address_book: AddressBookId::try_from("/sentinel/graph/").unwrap(),
        },
        SyncScope::GoogleCalendar {
            account: account(),
            calendar: CalendarId::try_from("/sentinel/google/").unwrap(),
        },
    ] {
        let mut rekeyed = scope.clone();
        rekeyed.rekey_ids(&mut |id| format!("{id}~k"));
        assert_eq!(rekeyed, scope);
    }
}

#[test]
fn respell_ids_keeps_an_id_the_spelling_refuses() {
    let mut id = EventId::try_from("/c/a?b").unwrap();
    id.respell_ids();
    assert_eq!(id.as_str(), "/c/a?b");
    let mut set = BTreeSet::from([
        ContactId::try_from("/c/a+b").unwrap(),
        ContactId::try_from("/c/a%2Bb").unwrap(),
    ]);
    set.respell_ids();
    assert_eq!(set.len(), 1);
}

#[test]
fn a_person_across_accounts_changes_only_its_dav_ids() {
    let graph = "AAMkAGI2TG93AAA=";
    let google = "people/c8675309";
    let dav = "/dav/card/a%40example.org/work/a%2bb.vcf";
    let mut person = Person {
        id: PersonId::new(1).unwrap(),
        display_name: None,
        sources: BTreeSet::from([source(graph), source(google), source(dav)]),
        kinds: BTreeSet::new(),
        names: vec![SourcedValue {
            value: "n".to_owned(),
            sources: BTreeSet::from([source(graph), source(google), source(dav)]),
        }],
        emails: Vec::new(),
        phones: Vec::new(),
        organizations: Vec::new(),
        titles: Vec::new(),
        is_saved: false,
        is_writable: false,
    };
    person.respell_ids();
    let canonical = "/dav/card/a@example.org/work/a%2Bb.vcf";
    let expected = BTreeSet::from([source(graph), source(google), source(canonical)]);
    assert_eq!(person.sources, expected);
    assert_eq!(person.names[0].sources, expected);
}
