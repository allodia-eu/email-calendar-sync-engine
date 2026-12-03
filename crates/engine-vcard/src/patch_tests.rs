use engine_core::{
    contact::{
        ContactField, ContactKind, ContactName, ContactPatch, FieldPatch, NameComponent,
        NameComponentKind, VcardVersion,
    },
    raw::RawVcard,
};
use serde_json::json;

use crate::{
    VcardError,
    conformance::carried,
    patch,
    test_cards::{read, rich_card, writable_card},
    write,
};

fn patched(base: &str, change: &ContactPatch) -> String {
    patch(base, change).unwrap().as_str().to_owned()
}

#[test]
fn raw_preserving_patch_sets_clears_and_keeps_the_rest() {
    let base = "BEGIN:VCARD\r\nVERSION:4.0\r\nKIND:individual\r\nFN:Old\r\nEMAIL:old@example.test\r\nX-KEEP:yes\r\nEND:VCARD\r\n";
    let replacement = writable_card();
    let mut change = ContactPatch::default();
    change.fields.insert(
        ContactField::Name,
        FieldPatch::Set(serde_json::to_value(replacement.name.unwrap()).unwrap()),
    );
    for (field, value) in [
        (
            ContactField::Notes,
            serde_json::to_value(&replacement.notes),
        ),
        (
            ContactField::Emails,
            serde_json::to_value(&replacement.emails),
        ),
        (
            ContactField::Phones,
            serde_json::to_value(&replacement.phones),
        ),
        (ContactField::Urls, serde_json::to_value(&replacement.urls)),
        (
            ContactField::Keywords,
            serde_json::to_value(&replacement.keywords),
        ),
    ] {
        change.fields.insert(field, FieldPatch::Set(value.unwrap()));
    }
    change.kind = Some(FieldPatch::Set(ContactKind::Organization));
    let raw = patched(base, &change);
    for expected in [
        "FN:Ada Lovelace",
        "NOTE;PROP-ID=note:First programmer",
        "EMAIL;PROP-ID=email:ada@example.test",
        "TEL;PROP-ID=phone:+44 123",
        "URL;PROP-ID=url:https://ada.example",
        "CATEGORIES:mathematician,programmer",
        "KIND:org",
        "X-KEEP:yes",
    ] {
        assert!(raw.contains(expected), "{expected}: {raw}");
    }
    assert!(!raw.contains("old@example.test"), "{raw}");
    assert!(raw.ends_with("END:VCARD\r\n"), "{raw}");

    let mut malformed = ContactPatch::default();
    malformed
        .fields
        .insert(ContactField::Name, FieldPatch::Set(json!("bad")));
    assert_eq!(
        patch(base, &malformed),
        Err(VcardError::InvalidField(ContactField::Name))
    );
    let clear_kind = ContactPatch {
        kind: Some(FieldPatch::Clear),
        ..ContactPatch::default()
    };
    assert!(!patched(base, &clear_kind).contains("KIND:"));
}

/// Every field can be set by a patch, in the card's own version, and reads back as set.
#[test]
fn every_field_patches_in_the_cards_version() {
    let rich = rich_card();
    let full = serde_json::to_value(&rich).unwrap();
    for version in [VcardVersion::V4, VcardVersion::V3] {
        let base = write(&writable_card(), version).unwrap();
        let mut change = ContactPatch::default();
        for field in crate::names::FIELDS {
            let key = match field {
                ContactField::Kind => "kind",
                ContactField::Name => "name",
                ContactField::Nicknames => "nicknames",
                ContactField::Emails => "emails",
                ContactField::Phones => "phones",
                ContactField::Addresses => "addresses",
                ContactField::Organizations => "organizations",
                ContactField::Titles => "titles",
                ContactField::Anniversaries => "anniversaries",
                ContactField::Notes => "notes",
                ContactField::Urls => "urls",
                ContactField::OnlineServices => "online_services",
                ContactField::Relations => "relations",
                ContactField::Languages => "languages",
                ContactField::PersonalInfo => "personal_info",
                ContactField::Calendars => "calendars",
                ContactField::SchedulingAddresses => "scheduling_addresses",
                ContactField::CryptoKeys => "crypto_keys",
                ContactField::Directories => "directories",
                ContactField::Keywords => "keywords",
                ContactField::TimeZone => "time_zone",
            };
            change
                .fields
                .insert(field, FieldPatch::Set(full[key].clone()));
        }
        let text = patched(base.as_str(), &change);
        assert!(text.contains(&format!("VERSION:{version}")), "{text}");
        let mut back = carried(&read(&text), version);
        let mut sent = carried(&rich, version);
        // What a patch does not touch: the identity, the media, the timestamps, the extras.
        for unpatched in [
            "uid",
            "media",
            "created",
            "updated",
            "vcard_props",
            "members",
        ] {
            back.remove(unpatched);
            sent.remove(unpatched);
        }
        assert_eq!(back, sent, "{text}");
    }
}

/// A name edit removes `FN` and `N` both, so it owes the card both again: dropping `N` would
/// delete the structured name the server held.
#[test]
fn a_name_edit_rewrites_the_structured_name_it_replaced() {
    let base = "BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Old Name\r\nN:Old;Name;;;\r\nEND:VCARD\r\n";
    let name = ContactName {
        full: Some("Ada Lovelace".into()),
        components: vec![
            NameComponent::new(NameComponentKind::Given, "Ada"),
            NameComponent::new(NameComponentKind::Surname, "Lovelace"),
            NameComponent::new(NameComponentKind::Suffix, "Countess"),
        ],
        ..ContactName::default()
    };
    let mut change = ContactPatch::default();
    change.fields.insert(
        ContactField::Name,
        FieldPatch::Set(serde_json::to_value(&name).unwrap()),
    );
    let raw = patched(base, &change);
    assert!(raw.contains("FN:Ada Lovelace"), "{raw}");
    assert!(raw.contains("N:Lovelace;Ada;;;Countess"), "{raw}");
    assert!(!raw.contains("N:Old;Name"), "{raw}");
    assert_eq!(
        read(&raw).name.unwrap().components,
        vec![
            NameComponent::new(NameComponentKind::Surname, "Lovelace"),
            NameComponent::new(NameComponentKind::Given, "Ada"),
            NameComponent::new(NameComponentKind::Suffix, "Countess"),
        ]
    );
}

/// A patch removes a field by any name either version gives it: `TITLE` and `ROLE` are one
/// field, and a 3.0 card's `X-ANNIVERSARY` is 4.0's `ANNIVERSARY`.
#[test]
fn a_patch_removes_a_field_under_every_name() {
    let base = "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Ada\r\nN:;Ada;;;\r\nORG:Old Firm\r\nROLE:Clerk\r\n\
                X-ANNIVERSARY:1835-07-08\r\nitem1.TITLE:Old\r\nEND:VCARD\r\n";
    let mut change = ContactPatch::default();
    for field in [ContactField::Titles, ContactField::Anniversaries] {
        change.fields.insert(field, FieldPatch::Clear);
    }
    let raw = patched(base, &change);
    for gone in ["Clerk", "X-ANNIVERSARY", "TITLE"] {
        assert!(!raw.contains(gone), "{gone}: {raw}");
    }
    assert!(raw.contains("ORG:Old Firm"), "{raw}");
}

#[test]
fn a_2_1_card_is_not_patched_and_a_card_without_a_version_is_patched_as_4_0() {
    let change = ContactPatch {
        kind: Some(FieldPatch::Set(ContactKind::Group)),
        ..ContactPatch::default()
    };
    assert_eq!(
        patch(
            "BEGIN:VCARD\r\nVERSION:2.1\r\nFN:Ada\r\nEND:VCARD\r\n",
            &change
        ),
        Err(VcardError::UnsupportedVersion(VcardVersion::V2_1))
    );
    let raw = patched("BEGIN:VCARD\r\nFN:Ada\r\nEND:VCARD\r\n", &change);
    assert!(raw.contains("KIND:group\r\nEND:VCARD"), "{raw}");
    let _ = RawVcard::new(raw);
}

/// A grouped property's companions go with it, and a cleared name leaves the `FN` (and in 3.0
/// the `N`) both versions require.
#[test]
fn a_patch_takes_a_groups_companions_and_keeps_the_required_name() {
    let base = "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Ada\r\nN:;Ada;;;\r\n\
                item1.EMAIL:ada@example.test\r\nitem1.X-ABLabel:Lab\r\nitem2.X-ABLabel:Other\r\n\
                END:VCARD\r\n";
    let mut change = ContactPatch::default();
    change
        .fields
        .insert(ContactField::Emails, FieldPatch::Clear);
    change.fields.insert(ContactField::Name, FieldPatch::Clear);
    let raw = patched(base, &change);
    assert!(!raw.contains("item1."), "{raw}");
    assert!(raw.contains("item2.X-ABLabel:Other"), "{raw}");
    assert!(raw.contains("\r\nFN:\r\nN:;;;;\r\n"), "{raw}");
}

#[test]
fn a_name_patch_replaces_the_phonetic_forms_of_either_version() {
    let name = ContactName {
        components: vec![NameComponent::new(NameComponentKind::Given, "Ada")],
        ..ContactName::default()
    };
    let mut change = ContactPatch::default();
    change.fields.insert(
        ContactField::Name,
        FieldPatch::Set(serde_json::to_value(name).unwrap()),
    );
    for base in [
        "BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Old\r\nN;ALTID=1:Old;Old;;;\r\nN;ALTID=1;PHONETIC=ipa:Old;Old;;;\r\nX-PHONETIC-LAST-NAME:Old\r\nEND:VCARD\r\n",
        "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Old\r\nN:Old;Old;;;\r\nX-PHONETIC-FIRST-NAME:Old\r\nX-PHONETIC-LAST-NAME:Old\r\nEND:VCARD\r\n",
    ] {
        let text = patched(base, &change);
        assert!(
            !text.contains("Old") && !text.contains("PHONETIC"),
            "{text}"
        );
    }
}

/// A card with no name is named by its organisation, else its email address, as `write` names
/// it: a name edit owes the card that `FN` too, in both versions.
#[test]
fn a_name_edit_names_a_card_without_one_as_write_does() {
    for version in ["3.0", "4.0"] {
        let base = format!(
            "BEGIN:VCARD\r\nVERSION:{version}\r\nFN:Old\r\nN:Old;;;;\r\nORG:Firm\r\n\
             EMAIL:a@example.test\r\nEND:VCARD\r\n"
        );
        let mut change = ContactPatch::default();
        change.fields.insert(ContactField::Name, FieldPatch::Clear);
        let raw = patched(&base, &change);
        assert!(raw.contains("\r\nFN:Firm\r\n"), "{version}: {raw}");

        let mut change = ContactPatch::default();
        change.fields.insert(ContactField::Name, FieldPatch::Clear);
        change
            .fields
            .insert(ContactField::Organizations, FieldPatch::Clear);
        let raw = patched(&base, &change);
        assert!(
            raw.contains("\r\nFN:a@example.test\r\n"),
            "{version}: {raw}"
        );

        let mut change = ContactPatch::default();
        change.fields.insert(
            ContactField::Name,
            FieldPatch::Set(serde_json::to_value(ContactName::default()).unwrap()),
        );
        let raw = patched(&base, &change);
        assert!(raw.contains("\r\nFN:Firm\r\n"), "{version}: {raw}");
    }
}

/// A 4.0 card served with its `UID` escaped as text (`UID:q!$&'*\,\;` as Stalwart serves it,
/// `UID;VALUE=TEXT:q!$&'*\,\;` as Fastmail does) is sent back with the `UID` written as the writer
/// writes it, the form every server reads as the same card (FASTMAIL-1); a 3.0 card keeps its text
/// escapes.
#[test]
fn a_patched_card_writes_its_uid_as_the_writer_does() {
    let mut change = ContactPatch::default();
    change.fields.insert(
        ContactField::Name,
        FieldPatch::Set(serde_json::to_value(writable_card().name.unwrap()).unwrap()),
    );
    for served in [
        r"UID:q!$&'*\,\;",
        r"UID;VALUE=TEXT:q!$&'*\,\;",
        r"item1.UID:q!$&'*\,\;",
    ] {
        let four = format!("BEGIN:VCARD\r\nVERSION:4.0\r\n{served}\r\nFN:Old\r\nEND:VCARD\r\n");
        let sent = patched(&four, &change);
        assert!(sent.contains("\r\nUID:q!$&'*,;\r\n"), "{served}: {sent}");
    }
    let three =
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:q!$&'*\\,\\;\r\nFN:Old\r\nN:Old;;;;\r\nEND:VCARD\r\n";
    assert!(patched(three, &change).contains("\r\nUID:q!$&'*\\,\\;\r\n"));
}
