//! A Graph contact with every field, a minimal one, and one with a photo, read and written as
//! vCard 4.0 and 3.0: what the card holds comes back from the vCard parser.

use engine_core::{
    contact::{ContactCard, ContactSourceClass, VcardVersion},
    ids::{AccountId, AddressBookId, ContactId, Uid},
};
use engine_provider::ContactsProvider;
use engine_vcard::conformance::carried;
use serde_json::{Value, json};

use crate::{
    GraphContactProvider, contact_normalize,
    test_support::{fake_client_fallible, json},
};

const FULL: &str = include_str!("../tests/fixtures/contacts/contact_full.json");
const MINIMAL: &str = include_str!("../tests/fixtures/contacts/contact_minimal.json");
const SNAPSHOT: &str = include_str!("../tests/fixtures/contacts/contacts_delta_snapshot.json");

fn read(value: &Value) -> ContactCard {
    let mut card = contact_normalize::card(
        value,
        AddressBookId::try_from("graph-personal-root").unwrap(),
        ContactSourceClass::Personal,
        true,
    )
    .unwrap();
    // A Graph contact has no UID; the host gives the card the one it is written under.
    card.uid = Some(Uid::new("urn:uuid:graph-contact").unwrap());
    card
}

fn texts(card: &ContactCard, field: &str) -> Vec<String> {
    carried(card, VcardVersion::V4)
        .remove(field)
        .unwrap_or_default()
        .into_iter()
        .collect()
}

#[test]
fn every_outlook_field_reads_into_the_card() {
    let card = read(&json(FULL));
    assert_eq!(texts(&card, "nicknames"), ["Enchantress of Numbers||None"]);
    assert_eq!(
        texts(&card, "online_services"),
        [
            "None|None|Some(\"ada.chat@example.test\")",
            "None|Some(\"sip:ada@example.test\")|None",
        ]
    );
    assert_eq!(
        texts(&card, "relations"),
        [
            "assistant|Some(\"Mary Somerville\")",
            "child|Some(\"Anne Isabella King\")",
            "child|Some(\"Byron King\")",
            "manager|Some(\"Charles Babbage\")",
            "spouse|Some(\"William King\")",
        ]
    );
    assert_eq!(
        texts(&card, "titles"),
        ["role|Mathematician", "title|Chief Engineer"]
    );
    assert_eq!(texts(&card, "urls"), ["https://example.test/ada|None"]);
    assert!(
        card.urls.values().all(|url| url.contexts.contains("work")),
        "the business home page is a work link"
    );
    assert_eq!(texts(&card, "created"), ["2026-07-27T12:15:27Z"]);
    assert_eq!(texts(&card, "updated"), ["2026-11-30T10:15:00Z"]);
    let kept: Vec<String> = texts(&card, "vcard_props")
        .iter()
        .map(|prop| prop.split('|').next().unwrap().to_owned())
        .collect();
    assert_eq!(
        kept,
        [
            "\"x-ms-file-as\"",
            "\"x-ms-initials\"",
            "\"x-ms-office-location\"",
            "\"x-phonetic-org\"",
        ]
    );
    let name = card.name.as_ref().unwrap();
    assert_eq!(
        name.components.len(),
        5,
        "prefix, given, middle, surname, suffix"
    );
    let phonetic: Vec<_> = name
        .components
        .iter()
        .filter_map(|part| Some((part.value.as_str(), part.phonetic.as_deref()?)))
        .collect();
    assert_eq!(phonetic, [("Ada", "エイダ"), ("Lovelace", "ラブレース")]);
    assert_eq!(card.addresses.len(), 3);
    assert_eq!(card.phones.len(), 4);
    assert_eq!(card.emails.len(), 3);
}

/// The promise this module exists for: a Graph contact written as either version reads back with
/// every value a vCard carries, for a full card, a minimal one, and the captured snapshot's.
#[test]
fn a_graph_contact_round_trips_through_both_vcard_versions() {
    let mut cards = vec![read(&json(FULL)), read(&json(MINIMAL))];
    let snapshot = json(SNAPSHOT);
    cards.extend(snapshot["value"].as_array().unwrap().iter().map(read));
    for card in cards {
        for version in [VcardVersion::V4, VcardVersion::V3] {
            let text = engine_vcard::write(&card, version).unwrap();
            let back = engine_vcard::parse(
                text.as_str(),
                ContactId::try_from("/book/card.vcf").unwrap(),
                AddressBookId::try_from("/book/").unwrap(),
            )
            .unwrap();
            assert_eq!(
                carried(&back, version),
                carried(&card, version),
                "{}",
                text.as_str()
            );
        }
    }
}

/// Everything Graph's `contact` has reaches the vCard, apart from what the card states twice:
/// the folder, the email slots `emailAddresses` repeats, and each address's display name.
#[test]
fn the_full_contact_writes_every_value_it_holds() {
    let text = engine_vcard::write(&read(&json(FULL)), VcardVersion::V4).unwrap();
    let unfolded = text.as_str().replace("\r\n ", "");
    for expected in [
        "\r\nN:Lovelace;Ada;Byron;Dr.;Jr.\r\n",
        "\r\nX-PHONETIC-FIRST-NAME:エイダ\r\n",
        "\r\nX-PHONETIC-LAST-NAME:ラブレース\r\n",
        "NICKNAME;PROP-ID=nickname:Enchantress of Numbers",
        "ADR;TYPE=work;PROP-ID=business:;;Keizersgracht 1\\nFloor 2;Amsterdam;Noord-Holland;1015 CJ;Netherlands",
        "ADR;TYPE=other;PROP-ID=other:;;梅田1-1;Ōsaka;大阪府;530-0001;Japan",
        "ADR;TYPE=home;PROP-ID=home;CC=CH:;;Bahnhofstraße 3;Zürich;;8001;CH",
        "BDAY;PROP-ID=birthday:18151210",
        "NOTE;PROP-ID=notes:First line of the note.\\nSecond line\\; with a semicolon\\, and a comma.\\n\\nA paragraph after a blank line.",
        "IMPP;PROP-ID=im-0:sip:ada@example.test",
        "SOCIALPROFILE;PROP-ID=im-1;VALUE=text:ada.chat@example.test",
        "RELATED;TYPE=spouse;PROP-ID=spouse;VALUE=text:William King",
        "ROLE;PROP-ID=profession:Mathematician",
        "ORG;PROP-ID=organization:Analytical Engines BV;Research",
        "TEL;TYPE=home,cell;PROP-ID=phone-3:+31 6 1234 5678",
        "CATEGORIES:Engineering,Fixture",
        "X-PHONETIC-ORG:アナリティカル エンジンズ",
        "X-MS-OFFICE-LOCATION:Building 4\\, room 2.17",
    ] {
        assert!(unfolded.contains(expected), "{expected}: {unfolded}");
    }
    assert!(
        !unfolded.contains("PHOTO"),
        "a photo held by reference is not written empty"
    );
}

/// The photo is a request of its own; `engine_vcard::inline_photos` brings it into the card, so
/// the vCard carries the image.
#[tokio::test]
async fn the_photo_comes_into_the_card_through_the_provider() {
    let provider = GraphContactProvider::personal(fake_client_fallible(vec![(
        "/contacts/contact-full/photo/$value",
        Ok(json!("photo-bytes")),
    )]));
    let mut card = read(&json(FULL));
    let account = AccountId::try_from("account").unwrap();
    engine_vcard::inline_photos(&provider as &dyn ContactsProvider, &account, &mut card)
        .await
        .unwrap();
    let photo = &card.media.values().next().unwrap().value;
    assert_eq!(
        photo.uri,
        "data:application/octet-stream;base64,cGhvdG8tYnl0ZXM="
    );
    let text = engine_vcard::write(&card, VcardVersion::V3).unwrap();
    assert!(
        text.as_str()
            .contains("PHOTO;ENCODING=b;TYPE=OCTET-STREAM:cGhvdG8tYnl0ZXM="),
        "{}",
        text.as_str()
    );

    // A contact Graph holds no photo for loses the resource, and writes none.
    let provider = GraphContactProvider::personal(fake_client_fallible(vec![(
        "/contacts/contact-full/photo/$value",
        Err((404, json!({"error": {"code": "ErrorItemNotFound"}}))),
    )]));
    let mut card = read(&json(FULL));
    engine_vcard::inline_photos(&provider, &account, &mut card)
        .await
        .unwrap();
    assert!(card.media.is_empty());
}
