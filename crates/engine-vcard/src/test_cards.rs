//! Cards the tests write.

use engine_core::{
    contact::{
        Anniversary, ContactAddress, ContactCard, ContactEmail, ContactKind, ContactLanguage,
        ContactMember, ContactName, ContactNickname, ContactNote, ContactOnlineService,
        ContactPhone, ContactProperty, ContactRelation, ContactResource, NameComponent,
        NameComponentKind, Organization, OrganizationUnit, PersonalInfo, PropertyId, Title,
    },
    ids::{AddressBookId, ContactId, Uid},
    membership::Memberships,
    time::UtcDateTime,
};

use crate::{add_text_property, parse};

pub(crate) fn id(value: &str) -> PropertyId {
    PropertyId::new(value).unwrap()
}

fn with<T>(value: T, contexts: &[&str], preference: Option<u8>) -> ContactProperty<T> {
    let mut property = ContactProperty::new(value);
    property.contexts = contexts
        .iter()
        .map(|context| (*context).to_owned())
        .collect();
    property.preference = preference;
    property
}

pub(crate) fn writable_card() -> ContactCard {
    let book = AddressBookId::try_from("/contacts/").unwrap();
    let mut card = ContactCard::new(
        ContactId::try_from("/contacts/ada.vcf").unwrap(),
        Memberships::of_one(book),
    );
    card.uid = Some(Uid::new("ada").unwrap());
    card.kind = ContactKind::Individual;
    card.name = Some(ContactName {
        full: Some("Ada Lovelace".into()),
        ..ContactName::default()
    });
    card.emails.insert(
        id("email"),
        ContactProperty::new(ContactEmail::new("ada@example.test")),
    );
    card.phones.insert(
        id("phone"),
        ContactProperty::new(ContactPhone {
            number: "+44 123".into(),
            ..ContactPhone::default()
        }),
    );
    card.organizations.insert(
        id("organization"),
        ContactProperty::new(Organization {
            name: "Analytical Engines".into(),
            units: vec![OrganizationUnit {
                name: "Research".into(),
                ..OrganizationUnit::default()
            }],
            ..Organization::default()
        }),
    );
    card.titles.insert(
        id("title"),
        ContactProperty::new(Title {
            name: "Mathematician".into(),
            kind: Some("title".into()),
            ..Title::default()
        }),
    );
    card.notes.insert(
        id("note"),
        ContactProperty::new(ContactNote::new("First programmer")),
    );
    card.urls.insert(
        id("url"),
        ContactProperty::new(ContactResource {
            uri: "https://ada.example".into(),
            ..ContactResource::default()
        }),
    );
    card.keywords
        .extend(["mathematician".into(), "programmer".into()]);
    card
}

fn resource(uri: &str, kind: Option<&str>) -> ContactResource {
    ContactResource {
        uri: uri.into(),
        kind: kind.map(str::to_owned),
        ..ContactResource::default()
    }
}

/// A card with a value in every field a vCard carries, with text that needs escaping, folding
/// and non-ASCII handling.
pub(crate) fn rich_card() -> ContactCard {
    let mut card = writable_card();
    card.uid = Some(Uid::new("urn:uuid:7d4b0c55-rich").unwrap());
    card.name = Some(ContactName {
        full: Some("Dr. Ada Augusta King, Countess of Lovelace".into()),
        components: vec![
            NameComponent::new(NameComponentKind::Prefix, "Dr."),
            NameComponent::new(NameComponentKind::Given, "Ada").with_phonetic("エイダ"),
            NameComponent::new(NameComponentKind::Middle, "Augusta"),
            NameComponent::new(NameComponentKind::Surname, "King; Byron")
                .with_phonetic("Kingu; Baironu"),
            NameComponent::new(NameComponentKind::Suffix, "Countess, of Lovelace"),
        ],
        sort_as: [("surname".to_owned(), "King".to_owned())].into(),
        ..ContactName::default()
    });
    card.nicknames.insert(
        id("nick"),
        ContactProperty::new(ContactNickname::new("Ada")),
    );
    card.emails.insert(
        id("email-work"),
        with(
            ContactEmail::new("ada@work.example.test"),
            &["work"],
            Some(1),
        ),
    );
    card.phones.insert(
        id("mobile"),
        with(
            ContactPhone {
                number: "+44 7700 900123".into(),
                features: ["mobile".to_owned(), "voice".to_owned()].into(),
            },
            &["private"],
            None,
        ),
    );
    card.phones.insert(
        id("fax"),
        with(
            ContactPhone {
                number: "+44 20 7946 0000".into(),
                features: ["fax".to_owned()].into(),
            },
            &["work"],
            None,
        ),
    );
    card.addresses.insert(
        id("home"),
        with(
            ContactAddress {
                full: Some("12 St James's Square\nLondon SW1Y 4JH".into()),
                components: [
                    (
                        "street".to_owned(),
                        vec!["12 St James's Square\nFloor 2".to_owned()],
                    ),
                    ("locality".to_owned(), vec!["London".to_owned()]),
                    ("postcode".to_owned(), vec!["SW1Y 4JH".to_owned()]),
                    ("country".to_owned(), vec!["United Kingdom".to_owned()]),
                ]
                .into(),
                country_code: Some("GB".into()),
                coordinates: Some("geo:51.5074,-0.1347".into()),
                time_zone: Some("Europe/London".into()),
                ..ContactAddress::default()
            },
            &["private"],
            Some(1),
        ),
    );
    card.titles.insert(
        id("role"),
        ContactProperty::new(Title {
            name: "Analyst".into(),
            kind: Some("role".into()),
            ..Title::default()
        }),
    );
    for (key, date, kind, place) in [
        ("birthday", "1815-12-10", "birth", Some("London")),
        ("wedding", "1835-07-08", "wedding", None),
        ("death", "1852-11-27", "death", Some("Marylebone")),
    ] {
        card.anniversaries.insert(
            id(key),
            ContactProperty::new(Anniversary {
                date: date.into(),
                kind: Some(kind.into()),
                place: place.map(str::to_owned),
            }),
        );
    }
    card.notes.insert(
        id("note"),
        ContactProperty::new(ContactNote::new(
            "Wrote the first published program.\nNotes: Ménabréa, translated; annotated, 1843. "
                .repeat(3),
        )),
    );
    card.urls.insert(
        id("url"),
        with(resource("https://ada.example/", None), &["work"], None),
    );
    card.media.insert(
        id("photo"),
        ContactProperty::new(resource(
            "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==",
            Some("photo"),
        )),
    );
    card.media.insert(
        id("logo"),
        ContactProperty::new(resource("https://ada.example/logo.png", Some("logo"))),
    );
    card.online_services.insert(
        id("xmpp"),
        ContactProperty::new(ContactOnlineService {
            service: Some("XMPP".into()),
            uri: Some("xmpp:ada@example.test".into()),
            user: None,
        }),
    );
    card.online_services.insert(
        id("handle"),
        ContactProperty::new(ContactOnlineService {
            service: Some("Mastodon".into()),
            uri: None,
            user: Some("@ada@social.example".into()),
        }),
    );
    card.relations.insert(
        id("spouse"),
        ContactProperty::new(ContactRelation {
            relation: ["spouse".to_owned()].into(),
            uid: Some("William King".into()),
            uri: None,
        }),
    );
    card.relations.insert(
        id("friend"),
        ContactProperty::new(ContactRelation {
            relation: ["friend".to_owned(), "colleague".to_owned()].into(),
            uid: Some("urn:uuid:babbage".into()),
            uri: None,
        }),
    );
    card.languages
        .insert(id("en"), with(ContactLanguage::new("en"), &[], Some(1)));
    card.languages
        .insert(id("fr"), with(ContactLanguage::new("fr"), &[], Some(2)));
    card.personal_info.insert(
        id("expertise"),
        ContactProperty::new(PersonalInfo {
            kind: "expertise".into(),
            value: "mathematics".into(),
        }),
    );
    card.calendars.insert(
        id("calendar"),
        ContactProperty::new(resource("https://ada.example/cal", Some("calendar"))),
    );
    card.calendars.insert(
        id("busy"),
        ContactProperty::new(resource("https://ada.example/busy", Some("freeBusy"))),
    );
    card.scheduling_addresses.insert(
        id("schedule"),
        ContactProperty::new(resource("mailto:ada@work.example.test", None)),
    );
    card.crypto_keys.insert(
        id("key"),
        ContactProperty::new(resource("https://ada.example/key.asc", None)),
    );
    card.directories.insert(
        id("entry"),
        ContactProperty::new(resource("https://dir.example/ada.vcf", Some("entry"))),
    );
    card.directories.insert(
        id("directory"),
        ContactProperty::new(resource("ldap://dir.example/", Some("directory"))),
    );
    card.keywords.insert("pioneer, computing".into());
    card.time_zone = Some("Europe/London".into());
    card.created = Some(UtcDateTime::new(2026, 7, 27, 12, 15, 27).unwrap());
    card.updated = Some(UtcDateTime::new(2026, 11, 30, 10, 15, 0).unwrap());
    add_text_property(&mut card, "X-PHONETIC-ORG", "Ēda; \"Ada\"");
    card
}

/// A group card.
pub(crate) fn group_card() -> ContactCard {
    let mut card = writable_card();
    card.kind = ContactKind::Group;
    card.uid = Some(Uid::new("urn:uuid:team").unwrap());
    card.members.insert(
        id("a"),
        ContactProperty::new(ContactMember::new("urn:uuid:ada")),
    );
    card.members.insert(
        id("b"),
        ContactProperty::new(ContactMember::new("urn:uuid:babbage")),
    );
    card
}

/// `raw`, read as a card in a book.
pub(crate) fn read(raw: &str) -> ContactCard {
    parse(
        raw,
        ContactId::try_from("/contacts/card.vcf").unwrap(),
        AddressBookId::try_from("/contacts/").unwrap(),
    )
    .unwrap()
}
