use engine_core::{
    contact::{ContactName, NameComponent, NameComponentKind},
    ids::{AddressBookId, ContactId},
    membership::Memberships,
};

use super::*;

fn card() -> ContactCard {
    ContactCard::new(
        ContactId::try_from("card-1").unwrap(),
        Memberships::of_one(AddressBookId::try_from("book-1").unwrap()),
    )
}

#[test]
fn a_components_phonetic_form_is_written_where_it_has_one() {
    let mut card = card();
    card.name = Some(ContactName {
        components: vec![
            NameComponent::new(NameComponentKind::Given, "Ada").with_phonetic("Eida"),
            NameComponent::new(NameComponentKind::Surname, "Lovelace"),
        ],
        phonetic_system: Some("ipa".into()),
        ..ContactName::default()
    });
    let object = writable_object(&card);
    assert_eq!(object["name"]["phoneticSystem"], "ipa");
    assert_eq!(object["name"]["components"][0]["phonetic"], "Eida");
    assert!(object["name"]["components"][1].get("phonetic").is_none());
}

/// RFC 9553 §2.2.1.1: a phonetic form needs a system or a script. A form that names no system
/// is sent with the script it is written in, and a component with no value carries none.
#[test]
fn a_phonetic_form_with_no_system_is_sent_with_its_script() {
    let mut card = card();
    card.name = Some(ContactName {
        components: vec![
            NameComponent::new(NameComponentKind::Given, "Ada").with_phonetic("エイダ"),
            NameComponent::new(NameComponentKind::Surname, "").with_phonetic("ラブレース"),
        ],
        phonetic_system: Some("script".into()),
        ..ContactName::default()
    });
    let object = writable_object(&card);
    assert!(object["name"].get("phoneticSystem").is_none(), "{object:?}");
    assert_eq!(object["name"]["phoneticScript"], "Hrkt");
    let components = object["name"]["components"].as_array().unwrap();
    assert_eq!(components.len(), 1, "{object:?}");
    assert_eq!(components[0]["phonetic"], "エイダ");

    card.name.as_mut().unwrap().phonetic_system = None;
    card.name.as_mut().unwrap().components[0].phonetic = Some("Eida".into());
    let object = writable_object(&card);
    assert_eq!(object["name"]["phoneticScript"], "Latn");
}

#[test]
fn the_script_of_a_phonetic_form_is_named_by_its_first_letter() {
    for (form, script) in [
        ("에이다", "Hang"),
        ("愛田", "Hani"),
        ("Эйда", "Cyrl"),
        ("Έιντα", "Grek"),
        ("אדה", "Hebr"),
        ("ادا", "Arab"),
        ("एडा", "Deva"),
        ("เอดา", "Thai"),
        ("12", "Zzzz"),
        ("\u{10330}", "Zzzz"),
    ] {
        let mut card = card();
        card.name = Some(ContactName {
            components: vec![
                NameComponent::new(NameComponentKind::Given, "Ada").with_phonetic(form),
            ],
            ..ContactName::default()
        });
        assert_eq!(
            writable_object(&card)["name"]["phoneticScript"],
            script,
            "{form}"
        );
    }
}
