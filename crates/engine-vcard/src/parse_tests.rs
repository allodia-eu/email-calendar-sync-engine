use engine_core::{
    contact::{ContactKind, NameComponentKind},
    ids::{AddressBookId, ContactId},
    raw::RawVcard,
};
use serde_json::json;

use crate::{VCARD_PROPS, VcardError, is_single_card, parse, test_cards::read, uid};

fn fixture(name: &str) -> &'static str {
    match name {
        "complete" => include_str!("../../engine-core/tests/fixtures/contacts/complete-card.vcf"),
        "group" => include_str!("../../engine-core/tests/fixtures/contacts/group.vcf"),
        "legacy" => include_str!("../../engine-core/tests/fixtures/contacts/legacy-malformed.vcf"),
        _ => unreachable!(),
    }
}

#[test]
fn parses_multi_email_group_and_preserves_unknown_lines() {
    let raw = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:group-1\r\nKIND:group\r\nFN:International Friends\r\nEMAIL;PROP-ID=team;TYPE=work;PREF=1:Team@BÜCHER.example\r\nEMAIL;TYPE=home:friends@example.net\r\nMEMBER:urn:uuid:alice\r\nX-AB-CUSTOM:keep-me\r\nEND:VCARD\r\n";
    let card = read(raw);
    assert_eq!(card.kind, ContactKind::Group);
    assert_eq!(card.emails.len(), 2);
    let team = card
        .emails
        .iter()
        .find(|(id, _)| id.as_str() == "team")
        .unwrap()
        .1;
    assert_eq!(team.preference, Some(1));
    assert!(team.contexts.contains("work"));
    assert_eq!(card.members.len(), 1);
    assert!(
        !card.is_writable,
        "the caller says whether a card is writable"
    );
    assert_eq!(card.raw_vcard.as_ref().map(RawVcard::as_str), Some(raw));
    assert_eq!(
        card.extended.get(VCARD_PROPS),
        Some(&json!([["x-ab-custom", {}, "unknown", "keep-me"]]))
    );
}

#[test]
fn comprehensive_international_vcard_maps_supported_fields() {
    let card = read(fixture("complete"));
    assert_eq!(card.kind, ContactKind::Individual);
    assert_eq!(card.name.as_ref().unwrap().components.len(), 2);
    assert_eq!(card.nicknames.len(), 1);
    assert_eq!(card.emails.len(), 2);
    assert_eq!(card.emails.values().next().unwrap().preference, Some(1));
    let phone = card.phones.values().next().unwrap();
    assert!(phone.value.features.contains("mobile"), "vCard's cell");
    let address = card.addresses.values().next().unwrap();
    assert!(address.contexts.contains("private"), "vCard's home");
    assert_eq!(
        address.value.coordinates.as_deref(),
        Some("geo:35.6852,139.7528")
    );
    assert_eq!(address.value.components["country"], ["JP"]);
    assert_eq!(card.organizations.len(), 1);
    assert_eq!(card.titles.len(), 1);
    assert_eq!(card.notes.len(), 1);
    assert_eq!(card.media.len(), 1);
    assert_eq!(
        card.extended.get(VCARD_PROPS),
        Some(&json!([[
            "x-acme-profile",
            {"x-order": "keep"},
            "unknown",
            "opaque"
        ]]))
    );
}

#[test]
fn group_and_malformed_legacy_cards_remain_syncable_and_lossless() {
    let group = read(fixture("group"));
    assert_eq!(group.kind, ContactKind::Group);
    assert_eq!(group.members.len(), 2);

    let legacy = read(fixture("legacy"));
    assert_eq!(legacy.emails.len(), 1);
    let email = legacy.emails.values().next().unwrap();
    assert_eq!(
        email.contexts.iter().collect::<Vec<_>>(),
        ["work"],
        "INTERNET is no context"
    );
    assert_eq!(legacy.addresses.len(), 1);
    let photo = legacy.media.values().next().unwrap();
    assert!(photo.value.uri.starts_with("data:image/jpeg;base64,"));
    assert!(
        photo.contexts.is_empty(),
        "an inline image's TYPE is its format"
    );
    assert!(
        legacy
            .raw_vcard
            .unwrap()
            .as_str()
            .contains("X-LEGACY-UNKNOWN")
    );
    assert_eq!(
        parse(
            "VERSION:4.0\r\nFN:Missing wrapper\r\n",
            ContactId::try_from("bad").unwrap(),
            AddressBookId::try_from("book").unwrap(),
        ),
        Err(VcardError::NotAVcard)
    );

    let dated = read(
        "BEGIN:VCARD\r\nVERSION:4.0\r\nBROKEN\r\nBDAY:18151210\r\nANNIVERSARY:1835-07-08\r\nEND:VCARD\r\n",
    );
    let read_dates: Vec<_> = dated
        .anniversaries
        .values()
        .map(|date| (date.value.date.as_str(), date.value.kind.as_deref()))
        .collect();
    assert_eq!(
        read_dates,
        [
            ("1815-12-10", Some("birth")),
            ("1835-07-08", Some("wedding"))
        ]
    );

    for (kind, expected) in [
        ("org", ContactKind::Organization),
        ("location", ContactKind::Location),
        ("device", ContactKind::Device),
        ("application", ContactKind::Application),
        ("x-kind", ContactKind::Other("x-kind".into())),
    ] {
        let raw = format!("BEGIN:VCARD\r\nVERSION:4.0\r\nKIND:{kind}\r\nEND:VCARD\r\n");
        assert_eq!(read(&raw).kind, expected);
    }
}

/// A 3.0 card spells 4.0's properties as Apple does; each reads as its 4.0 counterpart.
#[test]
fn a_3_0_card_reads_its_spelling_of_4_0_properties() {
    let card = read(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:x\r\nFN:Team\r\nN:;;;;\r\n\
         X-ADDRESSBOOKSERVER-KIND:group\r\nX-ADDRESSBOOKSERVER-MEMBER:urn:uuid:ada\r\n\
         X-ANNIVERSARY:1835-07-08\r\nX-ABRELATEDNAMES;TYPE=spouse;VALUE=text:William\r\n\
         X-SOCIALPROFILE;VALUE=text;X-SERVICE-TYPE=Mastodon:ada\r\nSORT-STRING:Lovelace\r\n\
         EMAIL;TYPE=INTERNET,pref:ada@example.test\r\n\
         ADR;TYPE=work:;;Street 1;Town;;;\r\nLABEL;TYPE=work:Street 1\\nTown\r\n\
         TZ;VALUE=text:Europe/London\r\nREV:20261130T101500Z\r\nEND:VCARD\r\n",
    );
    assert_eq!(card.kind, ContactKind::Group);
    assert_eq!(
        card.members.values().next().unwrap().value.uid,
        "urn:uuid:ada"
    );
    assert_eq!(
        card.anniversaries
            .values()
            .next()
            .unwrap()
            .value
            .kind
            .as_deref(),
        Some("wedding")
    );
    let relation = &card.relations.values().next().unwrap().value;
    assert!(relation.relation.contains("spouse"));
    assert_eq!(relation.uid.as_deref(), Some("William"));
    let service = &card.online_services.values().next().unwrap().value;
    assert_eq!(service.user.as_deref(), Some("ada"));
    assert_eq!(service.service.as_deref(), Some("Mastodon"));
    assert_eq!(
        card.name
            .as_ref()
            .unwrap()
            .sort_as
            .get("surname")
            .map(String::as_str),
        Some("Lovelace")
    );
    assert_eq!(card.emails.values().next().unwrap().preference, Some(1));
    assert_eq!(
        card.addresses
            .values()
            .next()
            .unwrap()
            .value
            .full
            .as_deref(),
        Some("Street 1\nTown")
    );
    assert_eq!(card.time_zone.as_deref(), Some("Europe/London"));
    assert!(card.updated.is_some());
}

#[test]
fn rfc_9554_name_slots_read_without_repeating_the_generation() {
    let card = read(
        "BEGIN:VCARD\r\nVERSION:4.0\r\nN;SORT-AS=\"Lovelace,Ada\":Lovelace;Ada;;;Jr.;King;Jr.\r\nEND:VCARD\r\n",
    );
    let name = card.name.unwrap();
    let kinds: Vec<_> = name
        .components
        .iter()
        .map(|component| (component.kind.clone(), component.value.as_str()))
        .collect();
    assert_eq!(
        kinds,
        [
            (NameComponentKind::Surname, "Lovelace"),
            (NameComponentKind::Given, "Ada"),
            (NameComponentKind::Suffix, "Jr."),
            (NameComponentKind::Surname2, "King"),
        ]
    );
    assert_eq!(name.sort_as["surname"], "Lovelace");
    assert_eq!(name.sort_as["given"], "Ada");
}

#[test]
fn the_uid_and_the_card_count_are_read_without_parsing_the_card() {
    let one = "BEGIN:VCARD\r\nVERSION:4.0\r\nitem1.UID;X-P=\"a:b\":urn:uuid:ada\r\nEND:VCARD\r\n";
    assert_eq!(uid(one).unwrap().as_str(), "urn:uuid:ada");
    assert!(is_single_card(one));
    assert!(!is_single_card(&format!("{one}{one}")));
    assert!(!is_single_card("not a card"));
    assert_eq!(uid("BEGIN:VCARD\r\nUID:\r\nEND:VCARD\r\n"), None);
}

#[test]
fn hostile_or_unusual_lines_read_without_loss_or_panic() {
    let card = read(
        "BEGIN:VCARD\r\nVERSION:4.0\r\nREV:abcéabcT123456Z\r\n\
         TEL;VALUE=uri;TYPE=\"voice,home\":tel:+1-555-0100\r\n\
         EMAIL;PROP-ID=e:one@example.test\r\nEMAIL;PROP-ID=e:two@example.test\r\n\
         X-FOO;TYPE=a;TYPE=b:x\r\nEND:VCARD\r\n",
    );
    assert_eq!(card.updated, None, "a REV that is no timestamp is none");
    let phone = card.phones.values().next().unwrap();
    assert!(phone.value.features.contains("voice"));
    assert_eq!(phone.contexts.iter().collect::<Vec<_>>(), ["private"]);
    let emails: Vec<_> = card
        .emails
        .iter()
        .map(|(id, email)| (id.as_str(), email.value.address.as_str()))
        .collect();
    assert_eq!(
        emails,
        [("e", "one@example.test"), ("e-1", "two@example.test")]
    );
    assert_eq!(
        card.extended.get(VCARD_PROPS),
        Some(&json!([["x-foo", {"type": ["a", "b"]}, "unknown", "x"]]))
    );
}

/// A 3.0 media property names its format in `TYPE`, a subtype of what the property holds; the
/// format is no context.
#[test]
fn a_3_0_media_format_reads_as_its_media_type() {
    let card = read(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nSOUND;ENCODING=b;TYPE=WAVE:UklGRg==\r\n\
         KEY;ENCODING=b;TYPE=PGP-KEYS:mQ==\r\nLOGO;TYPE=PNG;VALUE=uri:https://example.test/l.png\r\n\
         LABEL;TYPE=work:No address\r\nEND:VCARD\r\n",
    );
    let media: Vec<_> = card
        .media
        .values()
        .map(|media| (media.value.uri.as_str(), media.contexts.len()))
        .collect();
    assert_eq!(
        media,
        [
            ("https://example.test/l.png", 0),
            ("data:audio/wave;base64,UklGRg==", 0)
        ]
    );
    assert_eq!(
        card.crypto_keys.values().next().unwrap().value.uri,
        "data:application/pgp-keys;base64,mQ=="
    );
    let kept = card.extended.get(VCARD_PROPS).unwrap().to_string();
    assert!(
        kept.contains("No address"),
        "a label for no address is kept: {kept}"
    );
}

/// Nextcloud's example contact names its picture inline and has two `PHOTO` lines with no value,
/// whose ids (`photo-10`) would sort before the picture's: a line that names nothing is no
/// resource.
#[test]
fn a_media_line_with_no_value_is_no_resource() {
    let card = read(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nPHOTO;ENCODING=b;TYPE=PNG:iVBORw0KGgo=\r\n\
         PHOTO;VALUE=URI:\r\nPHOTO;ENCODING=b;TYPE=PNG: \r\nEND:VCARD\r\n",
    );
    let media: Vec<_> = card.media.values().map(|media| &media.value.uri).collect();
    assert_eq!(media, ["data:image/png;base64,iVBORw0KGgo="]);
}

fn phonetics(card: &engine_core::contact::ContactCard) -> Vec<(NameComponentKind, String, String)> {
    card.name
        .as_ref()
        .unwrap()
        .components
        .iter()
        .filter_map(|component| {
            Some((
                component.kind.clone(),
                component.value.clone(),
                component.phonetic.clone()?,
            ))
        })
        .collect()
}

#[test]
fn a_4_0_phonetic_name_fills_the_components_it_describes() {
    // The phonetic `N` may come before the name it belongs to, and `SCRIPT` has no field.
    let card = read(
        "BEGIN:VCARD\r\nVERSION:4.0\r\nN;ALTID=1;PHONETIC=PINY;SCRIPT=Latn:Sūn;Zhōngshān;;;\r\nN;ALTID=1:孫;中山;;;\r\nEND:VCARD\r\n",
    );
    let name = card.name.as_ref().unwrap();
    assert_eq!(name.phonetic_system.as_deref(), Some("piny"));
    assert_eq!(
        phonetics(&card),
        [
            (NameComponentKind::Surname, "孫".into(), "Sūn".into()),
            (NameComponentKind::Given, "中山".into(), "Zhōngshān".into()),
        ]
    );
}

#[test]
fn a_3_0_phonetic_name_fills_the_given_and_surname_and_is_not_kept_as_a_property() {
    let card = read(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nN:大久保;正彦;;;\r\nX-PHONETIC-FIRST-NAME:マサヒコ\r\nX-PHONETIC-LAST-NAME:オオクボ\r\nEND:VCARD\r\n",
    );
    assert_eq!(
        phonetics(&card),
        [
            (
                NameComponentKind::Surname,
                "大久保".into(),
                "オオクボ".into()
            ),
            (NameComponentKind::Given, "正彦".into(), "マサヒコ".into()),
        ]
    );
    assert!(
        card.extended.get(VCARD_PROPS).is_none(),
        "the field holds it, once"
    );
    // RFC 9553 needs a system or a script for any phonetic form: Apple's names no system.
    assert_eq!(
        card.name.as_ref().unwrap().phonetic_system.as_deref(),
        Some("script")
    );
}

#[test]
fn a_phonetic_form_of_an_unspelled_part_keeps_its_own_component() {
    let card = read(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nN:;;;;\r\nX-PHONETIC-FIRST-NAME:マサヒコ\r\nEND:VCARD\r\n",
    );
    assert_eq!(
        phonetics(&card),
        [(NameComponentKind::Given, String::new(), "マサヒコ".into())]
    );
}
