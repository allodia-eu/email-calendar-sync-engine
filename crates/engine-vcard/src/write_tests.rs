use engine_core::contact::{
    ContactCard, ContactKind, ContactName, NameComponent, NameComponentKind, VcardVersion,
};

use crate::{
    VcardError,
    conformance::carried,
    test_cards::{group_card, read, rich_card, writable_card},
    write,
};

fn written(card: &ContactCard, version: VcardVersion) -> String {
    write(card, version).unwrap().as_str().to_owned()
}

/// The writer's promise: every value a vCard carries comes back from the parser, in both
/// versions, for a card with a value in every field.
#[test]
fn every_carried_field_round_trips_in_both_versions() {
    let mut nameless = writable_card();
    nameless.name = None;
    for card in [rich_card(), group_card(), writable_card(), nameless] {
        for version in [VcardVersion::V4, VcardVersion::V3] {
            let text = written(&card, version);
            let back = read(&text);
            assert_eq!(carried(&back, version), carried(&card, version), "{text}");
            // A second pass changes nothing: the written card is a fixed point. (A 3.0 card has
            // no property ids, so the values come back in another order.)
            if version == VcardVersion::V4 {
                assert_eq!(written(&back, version), text);
            }
        }
    }
}

#[test]
fn a_card_is_written_with_its_uid_and_never_without_one() {
    let mut card = writable_card();
    card.uid = None;
    assert_eq!(write(&card, VcardVersion::V4), Err(VcardError::MissingUid));
    assert_eq!(
        write(&writable_card(), VcardVersion::V2_1),
        Err(VcardError::UnsupportedVersion(VcardVersion::V2_1))
    );
}

#[test]
fn create_vcard_includes_every_advertised_field() {
    let raw = written(&writable_card(), VcardVersion::V4);
    for expected in [
        "VERSION:4.0",
        "UID:ada",
        "KIND:individual",
        "FN:Ada Lovelace",
        "EMAIL;PROP-ID=email:ada@example.test",
        "TEL;PROP-ID=phone:+44 123",
        "ORG;PROP-ID=organization:Analytical Engines;Research",
        "TITLE;PROP-ID=title:Mathematician",
        "NOTE;PROP-ID=note:First programmer",
        "URL;PROP-ID=url:https://ada.example",
        "CATEGORIES:mathematician,programmer",
    ] {
        assert!(
            raw.contains(&format!("{expected}\r\n")),
            "{expected}: {raw}"
        );
    }
}

/// What each version spells differently: 4.0's parameters and properties against 3.0's.
#[test]
fn each_version_writes_its_own_spelling() {
    let unfolded = |version| written(&rich_card(), version).replace("\r\n ", "");
    let (v4, v3) = (unfolded(VcardVersion::V4), unfolded(VcardVersion::V3));
    for expected in [
        "PHOTO;PROP-ID=photo:data:image/png;base64,",
        "TEL;TYPE=home,cell,voice;PROP-ID=mobile:",
        "EMAIL;TYPE=work;PREF=1;PROP-ID=email-work:",
        "BDAY;PROP-ID=birthday:18151210",
        "BIRTHPLACE:London",
        "RELATED;TYPE=spouse;PROP-ID=spouse;VALUE=text:William King",
        "SOCIALPROFILE;PROP-ID=handle;SERVICE-TYPE=Mastodon;VALUE=text:@ada@social.example",
        "N;SORT-AS=King:King\\; Byron;Ada;Augusta;Dr.;Countess\\, of Lovelace",
        "X-PHONETIC-FIRST-NAME:エイダ",
        "X-PHONETIC-LAST-NAME:Kingu\\; Baironu",
        "REV:20261130T101500Z",
        "X-PHONETIC-ORG:Ēda\\; \"Ada\"",
    ] {
        assert!(v4.contains(expected), "{expected}: {v4}");
    }
    // SabreDAV (and Nextcloud) refuse a second `N`, which RFC 9554's phonetic form needs.
    assert_eq!(v4.matches("\r\nN;").count(), 1, "{v4}");
    for expected in [
        "PHOTO;ENCODING=b;TYPE=PNG:iVBOR",
        "LOGO;VALUE=uri:https://ada.example/logo.png",
        "EMAIL;TYPE=work,pref:",
        "BDAY:1815-12-10",
        "X-BIRTHPLACE:London",
        "X-ABRELATEDNAMES;TYPE=spouse;VALUE=text:William King",
        "X-SOCIALPROFILE;X-SERVICE-TYPE=Mastodon;VALUE=text:",
        "X-ANNIVERSARY:1835-07-08",
        "LABEL;TYPE=home,pref:12 St James's Square\\nLondon SW1Y 4JH",
        "SORT-STRING:King",
        "X-PHONETIC-FIRST-NAME:エイダ",
        "X-PHONETIC-LAST-NAME:Kingu\\; Baironu",
        "TZ;VALUE=text:Europe/London",
    ] {
        assert!(v3.contains(expected), "{expected}: {v3}");
    }
    assert!(!v3.contains("PROP-ID") && !v3.contains("KIND:"), "{v3}");
    let group = written(&group_card(), VcardVersion::V3);
    assert!(
        group.contains("X-ADDRESSBOOKSERVER-KIND:group\r\n"),
        "{group}"
    );
    assert!(
        group.contains("X-ADDRESSBOOKSERVER-MEMBER:urn:uuid:ada\r\n"),
        "{group}"
    );
}

#[test]
fn every_line_is_folded_within_75_octets() {
    for version in [VcardVersion::V4, VcardVersion::V3] {
        let text = written(&rich_card(), version);
        assert!(text.ends_with("END:VCARD\r\n"));
        for line in text.split("\r\n") {
            assert!(line.len() <= 75, "{line}");
        }
    }
}

/// `ContactKind::Other` carries host-supplied text, so it is as untrusted as any other written
/// value: a kind with a line break must not smuggle a property into the card.
#[test]
fn a_hostile_value_cannot_inject_vcard_properties() {
    let mut card = writable_card();
    card.kind = ContactKind::Other("individual\r\nEMAIL:attacker@evil.test".into());
    card.urls.values_mut().next().unwrap().value.uri =
        "https://a.example\r\nEMAIL:x@evil.test".into();
    let created = written(&card, VcardVersion::V4);
    assert!(created.contains("KIND:individual\\nEMAIL:attacker@evil.test"));
    assert!(
        !created.lines().any(|line| line.starts_with("EMAIL:")),
        "{created}"
    );
}

/// A card named only by its full name is written with an empty `N` in 4.0 too, as in 3.0, where
/// it is required: Google's CardDAV refuses a card without `N` (`400`) and fills it in from `FN`
/// (GOOGLE-4). An empty `N` adds no name the card does not have, and reads back as none.
#[test]
fn a_name_without_components_writes_an_empty_n_in_both_versions() {
    let mut plain = writable_card();
    plain.name = Some(ContactName {
        full: Some("Ada".into()),
        ..ContactName::default()
    });
    for version in [VcardVersion::V4, VcardVersion::V3] {
        let text = written(&plain, version);
        assert!(text.contains("\r\nFN:Ada\r\n"), "{text}");
        assert!(text.contains("\r\nN:;;;;\r\n"), "{version}: {text}");
        assert_eq!(read(&text).name, plain.name, "{text}");
    }

    // A card with no name still has the `FN` both versions require.
    let mut nameless = writable_card();
    nameless.name = None;
    assert!(written(&nameless, VcardVersion::V4).contains("FN:Analytical Engines\r\n"));

    // A secondary surname has a slot of its own in 4.0 and joins the family names in 3.0.
    let mut double = writable_card();
    double.name = Some(ContactName {
        components: vec![
            NameComponent::new(NameComponentKind::Surname, "García"),
            NameComponent::new(NameComponentKind::Surname2, "Márquez"),
            NameComponent::new(NameComponentKind::Given, "Gabriel"),
        ],
        ..ContactName::default()
    });
    assert!(written(&double, VcardVersion::V4).contains("N:García;Gabriel;;;;Márquez\r\n"));
    assert!(written(&double, VcardVersion::V3).contains("N:García,Márquez;Gabriel;;;\r\n"));
}

/// Every host value reaches the card escaped or without line breaks: a free-text date, a 3.0
/// inline image, and a `vCardProps` value of `unknown` type.
#[test]
fn no_host_value_writes_a_line_of_its_own() {
    let mut card = rich_card();
    card.anniversaries.values_mut().next().unwrap().value.date =
        "circa 1800\r\nEMAIL:evil@example.test".into();
    card.media.values_mut().next().unwrap().value.uri =
        "data:image/png;base64,AAAA\r\nEMAIL:evil@example.test".into();
    card.extended.set(
        crate::VCARD_PROPS,
        serde_json::json!([
            ["x-raw", {}, "unknown", "a\r\nEMAIL:evil@example.test"],
            ["x-text", {"x_p": "v"}, "text", "b\nEMAIL:evil@example.test"],
        ]),
    );
    for version in [VcardVersion::V4, VcardVersion::V3] {
        let text = written(&card, version);
        assert!(
            !text
                .split("\r\n")
                .any(|line| line.contains("EMAIL:evil") && line.starts_with("EMAIL")),
            "{text}"
        );
        assert!(
            text.contains("X-TEXT;X_P=v:b\\nEMAIL:evil@example.test"),
            "{text}"
        );
        assert!(
            !text.contains("X-RAW"),
            "a raw value with a line break is not written"
        );
    }
}

/// A `tel:` URI is a URI value: its `;ext=` is not text-escaped. 3.0 calls a number that takes
/// messages `msg`.
#[test]
fn a_tel_uri_is_written_unescaped_and_3_0_spells_text_msg() {
    let mut card = writable_card();
    let phone = card.phones.values_mut().next().unwrap();
    phone.value.number = "tel:+44-123;ext=5".into();
    phone.value.features.insert("text".into());
    let v4 = written(&card, VcardVersion::V4);
    assert!(
        v4.contains("TEL;TYPE=text;PROP-ID=phone;VALUE=uri:tel:+44-123;ext=5\r\n"),
        "{v4}"
    );
    let v3 = written(&card, VcardVersion::V3);
    assert!(v3.contains("TEL;TYPE=msg:tel:+44-123;ext=5\r\n"), "{v3}");
    for (text, version) in [(v4, VcardVersion::V4), (v3, VcardVersion::V3)] {
        assert_eq!(carried(&read(&text), version), carried(&card, version));
    }
}

/// A sort string list is quoted whole (RFC 6350 §5.9), so it reads back as written.
#[test]
fn sort_strings_are_one_quoted_list() {
    let mut card = writable_card();
    let name = card.name.as_mut().unwrap();
    name.components = vec![NameComponent::new(NameComponentKind::Surname, "van Harten")];
    name.sort_as = [
        ("surname".to_owned(), "Harten".to_owned()),
        ("given".to_owned(), "Rene".to_owned()),
    ]
    .into();
    let text = written(&card, VcardVersion::V4);
    assert!(
        text.contains("N;SORT-AS=\"Harten,Rene\":van Harten;;;;\r\n"),
        "{text}"
    );
    assert_eq!(
        read(&text).name.unwrap().sort_as,
        card.name.unwrap().sort_as
    );
}

/// A 3.0 `LABEL` that names no address is kept in `vCardProps` and written back.
#[test]
fn a_label_for_no_address_is_written_back() {
    let card = read(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:u\r\nFN:Ada\r\nN:;Ada;;;\r\n\
         LABEL;TYPE=work:No address\r\nEND:VCARD\r\n",
    );
    for version in [VcardVersion::V3, VcardVersion::V4] {
        let text = written(&card, version);
        assert!(
            text.contains("\r\nLABEL;TYPE=work:No address\r\n"),
            "{text}"
        );
        assert_eq!(written(&read(&text), version), text);
    }
}

/// A vCard has one phonetic string per kind of name part, so the forms of several components
/// of a kind are written joined and read back onto the first (`contacts.md`, "vCard").
#[test]
fn the_phonetic_forms_of_several_components_of_a_kind_come_back_joined_on_the_first() {
    let mut card = writable_card();
    card.name = Some(ContactName {
        components: vec![
            NameComponent::new(NameComponentKind::Given, "Ada").with_phonetic("ei-da"),
            NameComponent::new(NameComponentKind::Given, "Byron").with_phonetic("bai-ron"),
        ],
        ..ContactName::default()
    });
    for version in [VcardVersion::V4, VcardVersion::V3] {
        let text = written(&card, version);
        assert!(
            text.contains("X-PHONETIC-FIRST-NAME:ei-da bai-ron"),
            "{text}"
        );
        let back = read(&text);
        let forms: Vec<_> = back
            .name
            .unwrap()
            .components
            .into_iter()
            .map(|component| (component.value, component.phonetic))
            .collect();
        assert_eq!(
            forms,
            [
                ("Ada".to_owned(), Some("ei-da bai-ron".to_owned())),
                ("Byron".to_owned(), None)
            ]
        );
    }
}

/// The scheme of an inline photo is case-insensitive (RFC 3986 §3.1), here as in `inline_photos`.
#[test]
fn an_upper_case_data_scheme_is_an_inline_photo() {
    let mut card = rich_card();
    card.media.values_mut().next().unwrap().value.uri = "DATA:image/png;base64,iVBORw==".into();
    let text = written(&card, VcardVersion::V3);
    assert!(text.contains("LOGO;ENCODING=b;TYPE=PNG:iVBORw=="), "{text}");
}

/// A vCard 4.0 `UID` is a URI unless it says otherwise (RFC 6350 §6.7.6), and a URI's `,` and `;`
/// are not escaped; a 3.0 `UID` is text (RFC 2426 §3.6.7), and they are. Fastmail reads a 4.0 `UID`
/// without unescaping it, so a `UID` written `a\,b` is a different card there (FASTMAIL-1).
#[test]
fn a_uid_is_written_as_a_uri_in_4_and_as_text_in_3() {
    let mut card = writable_card();
    card.uid = Some(engine_core::ids::Uid::new("q!$&'*,;\\x").unwrap());
    let four = written(&card, VcardVersion::V4);
    assert!(four.contains("\r\nUID:q!$&'*,;\\\\x\r\n"), "{four}");
    let three = written(&card, VcardVersion::V3);
    assert!(three.contains(r"UID:q!$&'*\,\;\\x"), "{three}");
    for text in [four, three] {
        assert_eq!(read(&text).uid, card.uid, "{text}");
    }
}
