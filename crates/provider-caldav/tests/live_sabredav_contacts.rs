//! Gated live integration: CardDAV against the **SabreDAV** harness (`docker/sabredav/`), the
//! stack many hosted CardDAV services run. It stores a card byte for byte and keeps no index of
//! `UID`s, where Stalwart and Nextcloud refuse a second card with one. Skips unless
//! `SABREDAV_HTTP_ADDR` is set, so the offline `cargo test --workspace` stays green.

use core::time::Duration;

use engine_core::{
    contact::{
        Anniversary, ContactAddress, ContactCard, ContactDraft, ContactEmail, ContactField,
        ContactKind, ContactName, ContactPatch, ContactProperty, PropertyId,
    },
    ids::{AccountId, ContactId, Uid},
    membership::Memberships,
};
use engine_provider::ContactsProvider;
use provider_caldav::{CardDavConfig, CardDavProvider, Credentials};

/// Alice's seeded, empty address book.
const BOOK: &str = "default";

fn server() -> Option<(String, String, String)> {
    let addr = std::env::var("SABREDAV_HTTP_ADDR").ok()?;
    let user = std::env::var("SABREDAV_USER").unwrap_or_else(|_| "alice@test.local".to_owned());
    let pass = std::env::var("SABREDAV_PASS").unwrap_or_else(|_| "sabredav-alice-pw".to_owned());
    Some((format!("http://{addr}"), user, pass))
}

/// Connects bound to Alice's book, or `None` to skip.
async fn connect(test: &str) -> Option<CardDavProvider> {
    let Some((base, user, pass)) = server() else {
        eprintln!("skipping {test}: SABREDAV_HTTP_ADDR unset");
        return None;
    };
    let config = CardDavConfig::new(
        base,
        Credentials::Basic {
            username: user,
            password: pass,
        },
        engine_http::test_server::user_agent(),
    )
    .with_address_book(BOOK);
    let mut last = None;
    for _ in 0..15 {
        match CardDavProvider::connect(config.clone()).await {
            Ok(provider) => return Some(provider),
            Err(err) => {
                last = Some(err);
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
    }
    panic!("could not connect to the SabreDAV harness: {last:?}");
}

fn property(id: &str) -> PropertyId {
    PropertyId::new(id).unwrap()
}

fn address(
    street: &str,
) -> std::collections::BTreeMap<PropertyId, ContactProperty<ContactAddress>> {
    let mut home = ContactProperty::new(ContactAddress {
        components: [
            ("street".to_owned(), vec![street.to_owned()]),
            ("locality".to_owned(), vec!["London".to_owned()]),
        ]
        .into(),
        ..ContactAddress::default()
    });
    home.contexts.insert("private".into());
    [(property("home"), home)].into()
}

/// Discovery finds the book, and a card is created with an address and a birthday, read back,
/// has its address patched, and is deleted: the fields a create used to leave out.
#[tokio::test]
async fn sabredav_contact_write_round_trip() {
    let Some(provider) = connect("sabredav_contact_write_round_trip").await else {
        return;
    };
    let account = AccountId::try_from("sabredav-contacts-live").unwrap();
    let destination = provider
        .contact_destination()
        .expect("the seeded book is writable");
    assert!(
        destination
            .supported_fields
            .contains(ContactField::Addresses)
    );
    let mut card = ContactCard::new(
        ContactId::try_from("ignored-on-create").unwrap(),
        Memberships::of_one(destination.address_book.clone()),
    );
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("a clock after 1970")
        .as_nanos();
    card.uid = Some(Uid::new(format!("live-sabredav-{nonce}@test.local")).unwrap());
    card.kind = ContactKind::Individual;
    card.name = Some(ContactName {
        full: Some("Ada Lovelace".into()),
        ..ContactName::default()
    });
    card.emails.insert(
        property("email"),
        ContactProperty::new(ContactEmail::new("ada@test.local")),
    );
    card.addresses = address("12 St James's Square");
    card.anniversaries.insert(
        property("birthday"),
        ContactProperty::new(Anniversary {
            date: "1815-12-10".into(),
            kind: Some("birth".into()),
            place: None,
        }),
    );
    let created = provider
        .create_contact(
            &account,
            &ContactDraft {
                address_book: destination.address_book.clone(),
                card: card.clone(),
            },
        )
        .await
        .expect("create");
    let stored = provider
        .fetch_contact(&account, &created.contact)
        .await
        .expect("read the created card back");
    assert_eq!(stored.addresses, card.addresses);
    assert_eq!(stored.anniversaries, card.anniversaries);

    let mut patch = ContactPatch::default();
    patch
        .set_properties(ContactField::Addresses, &address("1 Dorset Street"))
        .unwrap();
    provider
        .patch_contact(&account, &stored, &patch)
        .await
        .expect("patch");
    let patched = provider
        .fetch_contact(&account, &created.contact)
        .await
        .expect("read the patched card back");
    assert_eq!(patched.addresses, address("1 Dorset Street"));
    assert_eq!(
        patched.anniversaries, card.anniversaries,
        "not in the patch"
    );
    provider
        .delete_contact(&account, &patched)
        .await
        .expect("clean up");
}

#[path = "contacts/uid_less_create.rs"]
mod uid_less_create;

/// A card created with no `UID` against SabreDAV (`contacts/uid_less_create.rs`).
#[tokio::test]
async fn sabredav_a_card_without_a_uid_is_created_with_the_one_minted() {
    let Some(provider) = connect("sabredav_a_card_without_a_uid").await else {
        return;
    };
    let account = AccountId::try_from("sabredav-contacts-live").unwrap();
    uid_less_create::uid_less_create_round_trip(&provider, &account).await;
}

#[cfg(feature = "import")]
#[path = "contacts/import.rs"]
mod contact_import;

/// Contact import against SabreDAV (`contacts/import.rs`).
#[cfg(feature = "import")]
#[tokio::test]
async fn sabredav_contact_import_round_trip() {
    let Some(provider) = connect("sabredav_contact_import_round_trip").await else {
        return;
    };
    let (base, user, pass) = server().expect("connected");
    let server = contact_import::DavServer {
        base,
        user,
        pass,
        refuses_second_uid: false,
    };
    let account = AccountId::try_from("sabredav-contact-import").unwrap();
    contact_import::import_round_trip(&provider, &account, &server).await;
}
