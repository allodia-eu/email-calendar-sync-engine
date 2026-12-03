//! Gated live checks against the Stalwart harness: what a create meets when the account already
//! holds an object of its `uid`, which is what a create retried after a lost answer meets.
//!
//! RFC 9610 §3 allows one `ContactCard` of a `uid` in an account, and Stalwart refuses a second
//! with `invalidProperties` naming `uid` (probed raw in `live_contact_uid`). The adapter must say
//! `Conflict`, as CardDAV does for the same retry. The event create is driven the same way and
//! it meets the same refusal. Each test first shows the control: the first create succeeds, so the
//! refusal is about the `uid` and not the request. Skips with no `STALWART_HTTP_ADDR`.

mod common;

use common::*;
use engine_core::{
    contact::{ContactCard, ContactDraft, ContactName},
    error::FailureClass,
    ids::{ContactId, Uid},
    membership::Memberships,
};
use engine_provider::{
    CalendarWrites, ContactSourceSync, ContactsProvider, EventDeletion, EventDraft,
};

const EVENT_UID: &str = "jmap-duplicate-uid@test.local";

#[tokio::test]
async fn a_second_card_of_a_held_uid_is_a_conflict() {
    let Some(provider) = setup("duplicate_card_uid").await else {
        return;
    };
    let books = match provider
        .sync_address_books(&account(), None)
        .await
        .expect("address books")
    {
        ContactSourceSync::Available { sync, .. } => sync.update.changed().to_vec(),
        ContactSourceSync::Unavailable(reason) => panic!("no address books: {reason:?}"),
    };
    let book = books
        .iter()
        .find(|book| book.is_writable)
        .expect("a writable address book")
        .id
        .clone();
    let provider = provider.with_contact_address_book(book.clone());
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("a clock after 1970")
        .as_nanos();
    let mut card = ContactCard::new(
        ContactId::try_from("ignored").unwrap(),
        Memberships::of_one(book.clone()),
    );
    card.uid = Some(Uid::new(format!("urn:uuid:live-duplicate-{nonce}")).unwrap());
    card.name = Some(ContactName {
        full: Some("Duplicate Uid".into()),
        ..ContactName::default()
    });
    let draft = ContactDraft {
        address_book: book,
        card,
    };

    let first = provider
        .create_contact(&account(), &draft)
        .await
        .expect("the first create");
    let again = provider.create_contact(&account(), &draft).await;
    let stored = provider
        .fetch_contact(&account(), &first.contact)
        .await
        .expect("the first card");
    provider
        .delete_contact(&account(), &stored)
        .await
        .expect("clean up");

    let err = again.expect_err("the second create is refused");
    assert_eq!(err.class(), FailureClass::Conflict, "{err}");
}

#[tokio::test]
async fn a_second_event_of_a_held_uid_is_a_conflict() {
    let Some(provider) = setup("duplicate_event_uid").await else {
        return;
    };
    pre_clean(&provider, EVENT_UID).await;
    let draft = EventDraft::new(
        calendar(&provider).await,
        Uid::new(EVENT_UID).unwrap(),
        "Duplicate uid",
        amsterdam("2026-06-01T10:00:00"),
        amsterdam("2026-06-01T11:00:00"),
        stamp(),
    );
    provider
        .create_event(&account(), &draft)
        .await
        .expect("the first create");
    let again = provider.create_event(&account(), &draft).await;
    let stored = require(&provider, EVENT_UID).await;
    provider
        .delete_event(&account(), None, &EventDeletion::of(&stored))
        .await
        .expect("clean up");
    let err = again.expect_err("the second create is refused");
    assert_eq!(err.class(), FailureClass::Conflict, "{err}");
}

/// Stalwart accepts a `uid` of 100 000 bytes, so no form it refuses could be
/// provoked, and the branch where a refusal naming `uid` finds no copy (`Permanent`) is pinned
/// offline with a fake that asserts the lookup (`write_outcome_tests.rs`). This pins what was
/// tried, so the day Stalwart starts refusing one the offline branch is the one to check live.
#[tokio::test]
async fn stalwart_accepts_an_over_long_uid() {
    let Some(provider) = setup("refused_card_uid").await else {
        return;
    };
    let books = match provider
        .sync_address_books(&account(), None)
        .await
        .expect("address books")
    {
        ContactSourceSync::Available { sync, .. } => sync.update.changed().to_vec(),
        ContactSourceSync::Unavailable(reason) => panic!("no address books: {reason:?}"),
    };
    let book = books
        .iter()
        .find(|book| book.is_writable)
        .expect("a writable address book")
        .id
        .clone();
    let provider = provider.with_contact_address_book(book.clone());
    for uid in ["x".repeat(100_000)] {
        let mut card = ContactCard::new(
            ContactId::try_from("ignored").unwrap(),
            Memberships::of_one(book.clone()),
        );
        card.uid = Uid::new(uid.clone()).ok();
        let draft = ContactDraft {
            address_book: book.clone(),
            card,
        };
        let receipt = provider
            .create_contact(&account(), &draft)
            .await
            .unwrap_or_else(|err| panic!("a uid of {} bytes: {err}", uid.len()));
        let stored = provider
            .fetch_contact(&account(), &receipt.contact)
            .await
            .expect("the card");
        provider
            .delete_contact(&account(), &stored)
            .await
            .expect("clean up");
    }
}
