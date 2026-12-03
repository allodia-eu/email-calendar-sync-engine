//! Gated live checks: other principals' address-book homes, found and opened over CardDAV.
//!
//! The Stalwart harness shares two address books with alice (`docker/stalwart/seed.sh`): the
//! `support` group's own, every right, and one of dave's, read-only. Bob's address-book home
//! refuses her. The listing asks each principal's `addressbook-home-set`, and binding settles on
//! the store's home and nowhere else.
//!
//! Skips with no `STALWART_HTTP_ADDR`.

use core::time::Duration;

use engine_core::{
    contact::{
        AddressBook, ContactCard, ContactDraft, ContactEmail, ContactName, ContactProperty,
        PropertyId,
    },
    ids::{AccountId, ContactId},
    membership::Memberships,
    sync::SearchDomain,
};
use engine_provider::{ContactSourceSync, ContactsProvider, Provider, SharedAccounts};
use provider_caldav::{CardDavConfig, CardDavProvider, Credentials};
use stalwart_harness::{
    CALENDAR_SHARE_OWNER, GROUP_CONTACT_EMAIL, Harness, SHARED_ADDRESS_BOOK_NAME,
    SHARED_CONTACT_EMAIL, SHARED_GROUP_ACCOUNT,
};

fn account() -> AccountId {
    AccountId::try_from("live-carddav-shared").unwrap()
}

fn ready(test: &str) -> Option<Harness> {
    let Some(harness) = Harness::from_env() else {
        eprintln!("skipping {test}: STALWART_HTTP_ADDR unset");
        return None;
    };
    harness
        .wait_until_ready(Duration::from_secs(30))
        .expect("ready");
    Some(harness)
}

fn config(harness: &Harness) -> CardDavConfig {
    CardDavConfig::new(
        format!("http://{}", harness.http_addr),
        Credentials::Basic {
            username: harness.account.clone(),
            password: harness.password.clone(),
        },
        engine_http::test_server::user_agent(),
    )
}

async fn own(harness: &Harness) -> CardDavProvider {
    CardDavProvider::connect(config(harness))
        .await
        .expect("connect")
}

/// Alice's provider bound to the store listed at `address`, on the book named `book`.
async fn bound_to(harness: &Harness, address: &str, book: &str) -> CardDavProvider {
    let store = own(harness)
        .await
        .resolve_shared_account(address)
        .await
        .unwrap_or_else(|err| panic!("{address} should resolve: {err}"));
    CardDavProvider::connect(
        config(harness)
            .with_shared_account(store.handle)
            .with_address_book(book),
    )
    .await
    .expect("bound connect")
}

async fn books(provider: &CardDavProvider) -> Vec<AddressBook> {
    match provider
        .sync_address_books(&account(), None)
        .await
        .expect("address books")
    {
        ContactSourceSync::Available { sync, .. } => sync.update.changed().to_vec(),
        ContactSourceSync::Unavailable(reason) => panic!("no address books: {reason:?}"),
    }
}

async fn emails(provider: &CardDavProvider) -> Vec<String> {
    match provider
        .sync_contacts(&account(), None)
        .await
        .expect("cards")
    {
        ContactSourceSync::Available { sync, .. } => sync
            .update
            .changed()
            .iter()
            .flat_map(|card| card.emails.values())
            .map(|email| email.value.address.clone())
            .collect(),
        ContactSourceSync::Unavailable(reason) => panic!("no cards: {reason:?}"),
    }
}

#[tokio::test]
async fn live_the_stores_sharing_an_address_book_are_listed() {
    let Some(harness) = ready("live_the_stores_sharing_an_address_book_are_listed") else {
        return;
    };
    let provider = own(&harness).await;
    assert_eq!(
        provider.connection_info().capabilities.shared_accounts(),
        SharedAccounts::Enumerable
    );
    let listed = provider.list_shared_accounts().await.expect("listing");
    let addresses: Vec<_> = listed.iter().filter_map(|s| s.address.clone()).collect();
    assert_eq!(addresses, [CALENDAR_SHARE_OWNER, SHARED_GROUP_ACCOUNT]);
    for store in &listed {
        assert_eq!(
            store.domains.iter().collect::<Vec<_>>(),
            [SearchDomain::Contacts]
        );
    }
}

/// Dave's book is read, and offers nothing to write.
#[tokio::test]
async fn live_a_read_only_shared_book_is_read_and_offers_no_write() {
    let Some(harness) = ready("live_a_read_only_shared_book_is_read_and_offers_no_write") else {
        return;
    };
    let dave = bound_to(&harness, CALENDAR_SHARE_OWNER, "shared").await;
    let books = books(&dave).await;
    assert_eq!(
        books
            .iter()
            .map(|book| book.name.as_str())
            .collect::<Vec<_>>(),
        [SHARED_ADDRESS_BOOK_NAME],
        "only the book dave shares is listed"
    );
    assert!(!books[0].is_writable, "{books:?}");
    assert_eq!(emails(&dave).await, [SHARED_CONTACT_EMAIL]);
    assert!(dave.contact_destination().is_none());
    // The bound provider still lists what the credential reaches.
    assert_eq!(dave.list_shared_accounts().await.expect("listing").len(), 2);
}

/// The group's book takes a card alice files there, and gives it back on delete.
#[tokio::test]
async fn live_a_writable_shared_book_takes_a_card_and_gives_it_back() {
    let Some(harness) = ready("live_a_writable_shared_book_takes_a_card_and_gives_it_back") else {
        return;
    };
    let group = bound_to(&harness, SHARED_GROUP_ACCOUNT, "default").await;
    assert!(
        emails(&group)
            .await
            .contains(&GROUP_CONTACT_EMAIL.to_owned())
    );
    let destination = group
        .contact_destination()
        .expect("the group's book takes writes");
    assert!(destination.writable);

    let mut card = ContactCard::new(
        ContactId::try_from("ignored").unwrap(),
        Memberships::of_one(destination.address_book.clone()),
    );
    card.name = Some(ContactName {
        full: Some("Live CardDAV Shared Write".into()),
        ..ContactName::default()
    });
    card.emails.insert(
        PropertyId::new("e1").unwrap(),
        ContactProperty::new(ContactEmail::new("live-carddav-shared@test.local")),
    );
    let created = group
        .create_contact(
            &account(),
            &ContactDraft {
                address_book: destination.address_book,
                card,
            },
        )
        .await
        .expect("create in the group's book");
    assert!(
        emails(&group)
            .await
            .contains(&"live-carddav-shared@test.local".to_owned())
    );
    let stored = group
        .fetch_contact(&account(), &created.contact)
        .await
        .expect("read back");
    group
        .delete_contact(&account(), &stored)
        .await
        .expect("delete from the group's book");
    assert!(
        !emails(&group)
            .await
            .contains(&"live-carddav-shared@test.local".to_owned())
    );
}
