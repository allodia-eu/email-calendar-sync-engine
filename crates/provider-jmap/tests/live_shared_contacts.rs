//! Gated live checks: address books in a store that is not the credential's, over JMAP.
//!
//! The harness (`docker/stalwart/seed.sh`) shares two address books with alice: the `support`
//! group's own, every right, and one of dave's, read-only. Bob shares none. Every shared account
//! *claims* contacts (STALWART-1), so the listing has to ask; this drives the request the adapter
//! builds, then binds a client to each store and reads, writes and deletes through it.
//!
//! Skips with no `STALWART_HTTP_ADDR`.

use std::time::Duration;

use engine_core::{
    contact::{
        AddressBook, ContactCard, ContactDraft, ContactEmail, ContactName, ContactProperty,
        PropertyId,
    },
    ids::{AccountId, ContactId},
    membership::Memberships,
    sync::SearchDomain,
};
use engine_provider::{ContactSourceSync, ContactsProvider, Provider};
use provider_jmap::{Credentials, JmapConfig, JmapProvider};
use stalwart_harness::{
    CALENDAR_SHARE_OWNER, GROUP_CONTACT_EMAIL, Harness, SHARED_ADDRESS_BOOK_NAME,
    SHARED_CONTACT_EMAIL, SHARED_GROUP_ACCOUNT,
};

fn account() -> AccountId {
    AccountId::try_from("live-shared-contacts").unwrap()
}

fn ready(test: &str) -> Option<Harness> {
    let Some(harness) = Harness::from_env() else {
        eprintln!("skipping {test}: STALWART_HTTP_ADDR unset");
        return None;
    };
    harness
        .wait_until_ready(Duration::from_secs(30))
        .expect("harness ready");
    Some(harness)
}

fn config(harness: &Harness) -> JmapConfig {
    JmapConfig::new(
        format!("http://{}", harness.http_addr),
        Credentials::basic(&harness.account, &harness.password),
        engine_http::test_server::user_agent(),
    )
}

/// Discovers `address` with alice's unbound client, then binds a second one to it.
async fn bound_to(harness: &Harness, address: &str) -> JmapProvider {
    let store = JmapProvider::connect(config(harness))
        .await
        .expect("connect")
        .resolve_shared_account(address)
        .await
        .unwrap_or_else(|err| panic!("{address} should resolve: {err}"));
    assert!(
        store.domains.contains(SearchDomain::Contacts),
        "{address} holds no address book: {store:?}"
    );
    JmapProvider::connect(config(harness).with_shared_account(store.handle))
        .await
        .expect("bound connect")
}

async fn books(provider: &JmapProvider) -> Vec<AddressBook> {
    match provider
        .sync_address_books(&account(), None)
        .await
        .expect("address books")
    {
        ContactSourceSync::Available { sync, .. } => sync.update.changed().to_vec(),
        ContactSourceSync::Unavailable(reason) => panic!("no address books: {reason:?}"),
    }
}

async fn cards(provider: &JmapProvider) -> Vec<ContactCard> {
    match provider
        .sync_contacts(&account(), None)
        .await
        .expect("cards")
    {
        ContactSourceSync::Available { sync, .. } => sync.update.changed().to_vec(),
        ContactSourceSync::Unavailable(reason) => panic!("no cards: {reason:?}"),
    }
}

fn emails(cards: &[ContactCard]) -> Vec<String> {
    cards
        .iter()
        .flat_map(|card| card.emails.values())
        .map(|email| email.value.address.clone())
        .collect()
}

#[tokio::test]
async fn live_a_store_sharing_an_address_book_is_listed_as_holding_contacts() {
    let Some(harness) = ready("live_a_store_sharing_an_address_book_is_listed_as_holding_contacts")
    else {
        return;
    };
    let listed = JmapProvider::connect(config(&harness))
        .await
        .expect("connect")
        .list_shared_accounts()
        .await
        .expect("enumerable");
    let holds_contacts = |address: &str| {
        listed
            .iter()
            .find(|store| store.address.as_deref() == Some(address))
            .unwrap_or_else(|| panic!("{address} is not listed: {listed:?}"))
            .domains
            .contains(SearchDomain::Contacts)
    };
    assert!(holds_contacts(SHARED_GROUP_ACCOUNT));
    assert!(holds_contacts(CALENDAR_SHARE_OWNER));
    let bob = harness.read_only_share_owner().address.clone();
    assert!(!holds_contacts(&bob), "bob shares no address book");
}

/// Dave's book is read and offers nothing to write: his account is read-only to alice, and so is
/// the one book she can see.
#[tokio::test]
async fn live_a_read_only_shared_book_is_read_and_offers_no_write() {
    let Some(harness) = ready("live_a_read_only_shared_book_is_read_and_offers_no_write") else {
        return;
    };
    let dave = bound_to(&harness, CALENDAR_SHARE_OWNER).await;
    let books = books(&dave).await;
    assert_eq!(
        books
            .iter()
            .map(|book| book.name.as_str())
            .collect::<Vec<_>>(),
        [SHARED_ADDRESS_BOOK_NAME]
    );
    assert!(!books[0].is_writable, "{books:?}");
    assert_eq!(emails(&cards(&dave).await), [SHARED_CONTACT_EMAIL]);
    let bound = dave.with_contact_address_book(books[0].id.clone());
    assert!(
        bound
            .contact_destination()
            .is_none_or(|destination| !destination.writable),
        "{:?}",
        bound.contact_destination()
    );
}

/// The group's book is the group's: alice reads its card, and a card she files there lands in it
/// and is deleted from it, none of it in her own book.
#[tokio::test]
async fn live_a_writable_shared_book_takes_a_card_and_gives_it_back() {
    let Some(harness) = ready("live_a_writable_shared_book_takes_a_card_and_gives_it_back") else {
        return;
    };
    let group = bound_to(&harness, SHARED_GROUP_ACCOUNT).await;
    let books = books(&group).await;
    let book = books
        .iter()
        .find(|book| book.is_writable)
        .unwrap_or_else(|| panic!("no writable group book: {books:?}"))
        .id
        .clone();
    assert!(emails(&cards(&group).await).contains(&GROUP_CONTACT_EMAIL.to_owned()));
    let group = group.with_contact_address_book(book.clone());

    let mut card = ContactCard::new(
        ContactId::try_from("ignored").unwrap(),
        Memberships::of_one(book.clone()),
    );
    card.name = Some(ContactName {
        full: Some("Live Shared Write".into()),
        ..ContactName::default()
    });
    card.emails.insert(
        PropertyId::new("e1").unwrap(),
        ContactProperty::new(ContactEmail::new("live-shared-write@test.local")),
    );
    let created = group
        .create_contact(
            &account(),
            &ContactDraft {
                address_book: book,
                card,
            },
        )
        .await
        .expect("create in the group's book");
    let stored = group
        .fetch_contact(&account(), &created.contact)
        .await
        .expect("read back from the group's book");
    assert!(emails(&cards(&group).await).contains(&"live-shared-write@test.local".to_owned()));

    group
        .delete_contact(&account(), &stored)
        .await
        .expect("delete from the group's book");
    assert!(!emails(&cards(&group).await).contains(&"live-shared-write@test.local".to_owned()));
}
