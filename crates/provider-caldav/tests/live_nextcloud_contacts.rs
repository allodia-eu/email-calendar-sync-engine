//! Gated live integration: CardDAV against the **Nextcloud** harness (`docker/nextcloud/`).
//!
//! A Nextcloud address-book home holds books the account cannot write beside the ones it can:
//! the system address book of the instance's users, and the books apps generate (recently
//! contacted). Stalwart's harness account owns everything it sees, so this is the server that
//! shows the privileges each book reports reach the client. Skips unless `NEXTCLOUD_HTTP_ADDR`
//! is set, so the offline `cargo test --workspace` stays green.

use core::time::Duration;

use engine_core::{
    contact::{
        ContactCard, ContactDraft, ContactEmail, ContactField, ContactKind, ContactName,
        ContactPatch, ContactProperty, PropertyId,
    },
    ids::{AccountId, ContactId},
    membership::Memberships,
    sync::{SyncState, SyncUpdate},
};
use engine_provider::{ContactSourceSync, ContactsProvider, ScopeSync};
use provider_caldav::{CardDavConfig, CardDavProvider, Credentials};

/// The seeded, writable address book.
const BOOK: &str = "harness";

/// Connects bound to `book`, or `None` to skip (offline gate). Retries briefly so a
/// just-started container is tolerated.
async fn connect(test: &str, book: &str) -> Option<CardDavProvider> {
    let Ok(addr) = std::env::var("NEXTCLOUD_HTTP_ADDR") else {
        eprintln!("skipping {test}: NEXTCLOUD_HTTP_ADDR unset");
        return None;
    };
    let user = std::env::var("NEXTCLOUD_USER").unwrap_or_else(|_| "alice".to_owned());
    let pass = std::env::var("NEXTCLOUD_PASS").unwrap_or_else(|_| "nextcloud-alice-pw".to_owned());
    let config = CardDavConfig::new(
        format!("http://{addr}"),
        Credentials::Basic {
            username: user.clone(),
            password: pass,
        },
        engine_http::test_server::user_agent(),
    )
    .with_address_book(book);
    let mut last_err = None;
    for _ in 0..15 {
        match CardDavProvider::connect(config.clone()).await {
            Ok(provider) => {
                assert_eq!(
                    provider.principal_url(),
                    Some(format!("http://{addr}/remote.php/dav/principals/users/{user}/").as_str())
                );
                return Some(provider);
            }
            Err(err) => {
                last_err = Some(err);
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
    }
    panic!("could not connect to the Nextcloud harness: {last_err:?}");
}

/// Every book in the home is listed, and only the ones the account may add cards to say so.
#[tokio::test]
async fn nextcloud_lists_each_book_with_its_own_privileges() {
    let Some(provider) = connect("nextcloud_lists_each_book_with_its_own_privileges", BOOK).await
    else {
        return;
    };
    let account = AccountId::try_from("nextcloud-contacts-live").unwrap();

    let ContactSourceSync::Available { sync, .. } = provider
        .sync_address_books(&account, None)
        .await
        .expect("the home is listed")
    else {
        panic!("Nextcloud advertises address books");
    };
    let SyncUpdate::Snapshot { objects, .. } = sync.update else {
        panic!("an address-book listing is a snapshot");
    };
    let writable = |suffix: &str| {
        objects
            .iter()
            .find(|book| book.id.as_str().ends_with(suffix))
            .unwrap_or_else(|| panic!("{suffix} is listed"))
            .is_writable
    };
    assert!(writable("/contacts/"), "the default book");
    assert!(writable("/harness/"), "the seeded book");
    assert!(
        !writable("/z-server-generated--system/"),
        "the instance's users"
    );
    assert!(
        !writable("/z-app-generated--contactsinteraction--recent/"),
        "a book an app fills"
    );
}

/// Bound to a book the account can only read, the provider offers nowhere to create a card.
#[tokio::test]
async fn nextcloud_a_read_only_book_is_no_destination() {
    let Some(provider) = connect(
        "nextcloud_a_read_only_book_is_no_destination",
        "z-server-generated--system",
    )
    .await
    else {
        return;
    };
    assert!(provider.contact_destination().is_none());
    assert!(
        provider
            .rebind(BOOK)
            .expect("rebind")
            .contact_destination()
            .is_some(),
        "the seeded book in the same home is one"
    );
}

/// The recently contacted book does no `sync-collection` and says so with a `415`: it is read
/// through its CTag, and its cards are read-only.
#[tokio::test]
async fn nextcloud_reads_the_recently_contacted_book_through_its_ctag() {
    let Some(provider) = connect(
        "nextcloud_reads_the_recently_contacted_book_through_its_ctag",
        "z-app-generated--contactsinteraction--recent",
    )
    .await
    else {
        return;
    };
    let account = AccountId::try_from("nextcloud-contacts-live").unwrap();
    let first = synced(&provider, &account, None).await;
    assert!(
        first.next_cursor.as_str().starts_with("dav1:ctag:"),
        "read through its CTag: {:?}",
        first.next_cursor
    );
    assert!(matches!(first.update, SyncUpdate::Snapshot { .. }));

    let second = synced(&provider, &account, Some(&first.next_cursor)).await;
    let SyncUpdate::Delta {
        changed, removed, ..
    } = second.update
    else {
        panic!("an unmoved CTag is an empty delta");
    };
    assert!(changed.is_empty() && removed.is_empty());
}

/// The example contact Nextcloud puts in a new account's book names one picture inline and has
/// two `PHOTO` lines with no value: the card has the one picture, and it is served.
#[tokio::test]
async fn nextcloud_example_contact_shows_its_picture() {
    let Some(provider) = connect("nextcloud_example_contact_shows_its_picture", "contacts").await
    else {
        return;
    };
    let account = AccountId::try_from("nextcloud-contacts-live").unwrap();
    let SyncUpdate::Snapshot { objects, .. } = synced(&provider, &account, None).await.update
    else {
        panic!("a first pass is a snapshot");
    };
    let card = objects
        .iter()
        .find(|card| card.id.as_str().ends_with("/contacts/default"))
        .expect("the example contact");
    let media: Vec<_> = card.media.values().collect();
    assert_eq!(media.len(), 1, "a line with no value is no picture");
    let photo = provider
        .fetch_contact_photo(&account, card, &media[0].value)
        .await
        .expect("the picture is read")
        .expect("and there is one");
    assert!(photo.as_bytes().starts_with(b"\x89PNG"));
}

/// One contact pass over the bound book, which the harness serves.
async fn synced(
    provider: &CardDavProvider,
    account: &AccountId,
    cursor: Option<&SyncState>,
) -> ScopeSync<ContactCard> {
    match provider
        .sync_contacts(account, cursor)
        .await
        .expect("the book is read")
    {
        ContactSourceSync::Available { sync, .. } => sync,
        ContactSourceSync::Unavailable(reason) => panic!("unavailable: {reason:?}"),
    }
}

/// Create, read back, patch, read back and delete a card in the seeded book.
#[tokio::test]
async fn nextcloud_contact_write_round_trip() {
    let Some(provider) = connect("nextcloud_contact_write_round_trip", BOOK).await else {
        return;
    };
    let account = AccountId::try_from("nextcloud-contacts-live").unwrap();
    let destination = provider
        .contact_destination()
        .expect("writable destination");

    let mut card = ContactCard::new(
        ContactId::try_from("ignored-on-create").unwrap(),
        Memberships::of_one(destination.address_book.clone()),
    );
    // A fresh uid per run: a create is `If-None-Match: *`, so a run that aborted before its
    // cleanup would otherwise leave a card that refuses every later run.
    card.uid = Some(
        engine_core::ids::Uid::new(format!(
            "live-nextcloud-{}@test.local",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("a clock after 1970")
                .as_nanos()
        ))
        .unwrap(),
    );
    card.kind = ContactKind::Individual;
    card.name = Some(ContactName {
        full: Some("Ada Lovelace".into()),
        ..ContactName::default()
    });
    card.emails.insert(
        PropertyId::new("email").unwrap(),
        ContactProperty::new(ContactEmail::new("ada@test.local")),
    );

    let created = provider
        .create_contact(
            &account,
            &ContactDraft {
                address_book: destination.address_book.clone(),
                card,
            },
        )
        .await
        .expect("create");
    let stored = provider
        .fetch_contact(&account, &created.contact)
        .await
        .expect("read the created card back");
    assert_eq!(
        stored.name.as_ref().and_then(|name| name.full.as_deref()),
        Some("Ada Lovelace")
    );

    let mut replacement = std::collections::BTreeMap::new();
    replacement.insert(
        PropertyId::new("email").unwrap(),
        ContactProperty::new(ContactEmail::new("ada@example.invalid")),
    );
    let mut patch = ContactPatch::default();
    patch
        .set_properties(ContactField::Emails, &replacement)
        .unwrap();
    provider
        .patch_contact(&account, &stored, &patch)
        .await
        .expect("patch");
    let patched = provider
        .fetch_contact(&account, &created.contact)
        .await
        .expect("read the patched card back");
    assert_eq!(
        patched
            .emails
            .values()
            .map(|email| email.value.address.clone())
            .collect::<Vec<_>>(),
        vec!["ada@example.invalid".to_owned()]
    );
    assert_eq!(
        patched.name.as_ref().and_then(|name| name.full.as_deref()),
        Some("Ada Lovelace"),
        "the name was not in the patch, so the edit kept it"
    );

    provider
        .delete_contact(&account, &patched)
        .await
        .expect("clean up");
}

#[path = "contacts/uid_less_create.rs"]
mod uid_less_create;

/// A card created with no `UID` against Nextcloud (`contacts/uid_less_create.rs`).
#[tokio::test]
async fn nextcloud_a_card_without_a_uid_is_created_with_the_one_minted() {
    let Some(provider) = connect("nextcloud_a_card_without_a_uid", BOOK).await else {
        return;
    };
    let account = AccountId::try_from("nextcloud-contacts-live").unwrap();
    uid_less_create::uid_less_create_round_trip(&provider, &account).await;
}

#[cfg(feature = "import")]
#[path = "contacts/import.rs"]
mod contact_import;

/// Contact import against Nextcloud (`contacts/import.rs`).
#[cfg(feature = "import")]
#[tokio::test]
async fn nextcloud_contact_import_round_trip() {
    let Some(provider) = connect("nextcloud_contact_import_round_trip", BOOK).await else {
        return;
    };
    let server = contact_import::DavServer {
        base: format!("http://{}", std::env::var("NEXTCLOUD_HTTP_ADDR").unwrap()),
        user: std::env::var("NEXTCLOUD_USER").unwrap_or_else(|_| "alice".to_owned()),
        pass: std::env::var("NEXTCLOUD_PASS").unwrap_or_else(|_| "nextcloud-alice-pw".to_owned()),
        refuses_second_uid: true,
    };
    let account = AccountId::try_from("nextcloud-contact-import").unwrap();
    contact_import::import_round_trip(&provider, &account, &server).await;
}
