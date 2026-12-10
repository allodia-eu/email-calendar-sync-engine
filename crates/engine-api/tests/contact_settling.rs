//! A contact write whose reconcile met a busy contact scope is settled once that scope is free.
//!
//! The holder reads the whole address book **before** the write, parks, then commits that
//! read: it knows nothing of the write, and the write's own re-read was refused for the lease.
//! Only the engine remembering the debt brings the store up to date without a host call.

use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use async_trait::async_trait;
use engine_api::{
    AccountId, AddressBook, AddressBookId, Capabilities, ContactCard, ContactDestination,
    ContactDraft, ContactField, ContactFieldSet, ContactId, ContactPatch, ContactReconciled,
    ContactSourceClass, ContactsProvider, Engine, Provider, ProviderKey, WriteGuard,
};
use engine_core::{
    contact::{ContactEmail, ContactName, ContactProperty, PropertyId},
    membership::Memberships,
    sync::{SyncState, SyncUpdate},
};
use engine_provider::{
    CalendarSync, CalendarWrites, ConnectionInfo, ContactSourceSync, ContactWriteReceipt,
    ProviderError, ProviderResult, ScopeSync,
};
use tokio::{sync::oneshot, task::JoinHandle};

fn card(id: &str, name: &str) -> ContactCard {
    let mut card = ContactCard::new(
        ContactId::try_from(id).unwrap(),
        Memberships::of_one(AddressBookId::try_from("book").unwrap()),
    );
    card.name = Some(ContactName {
        full: Some(name.into()),
        ..ContactName::default()
    });
    card.uid = Some(engine_core::ids::Uid::new(id).unwrap());
    card.emails.insert(
        PropertyId::new("email").unwrap(),
        ContactProperty::new(ContactEmail::new(format!("{id}@example.test"))),
    );
    card.is_writable = true;
    card
}

/// An address book that keeps state, so a write is visible to a later read only.
#[derive(Clone)]
struct Book(Arc<Mutex<BTreeMap<String, ContactCard>>>);

impl Book {
    fn holding_ada() -> Self {
        Self(Arc::new(Mutex::new(BTreeMap::from([(
            "c1".to_owned(),
            card("c1", "Ada"),
        )]))))
    }
}

/// The book as a provider; its card read parks after reading when a gate is set.
struct Server {
    book: Book,
    started: Mutex<Option<oneshot::Sender<()>>>,
    release: Mutex<Option<oneshot::Receiver<()>>>,
    /// Single-card fetches fail once the gate has opened.
    unreadable_after: bool,
    parked: AtomicBool,
}

impl Server {
    fn open(book: &Book) -> Self {
        Self {
            book: book.clone(),
            started: Mutex::new(None),
            release: Mutex::new(None),
            unreadable_after: false,
            parked: AtomicBool::new(false),
        }
    }
}

#[async_trait]
impl Provider for Server {
    fn connection_info(&self) -> ConnectionInfo {
        ConnectionInfo::new(
            Capabilities::none()
                .with_contacts()
                .with_contact_writes(WriteGuard::Absent),
        )
    }
}

impl CalendarSync for Server {}
impl engine_provider::MailboxWrites for Server {}
impl CalendarWrites for Server {}

#[async_trait]
impl ContactsProvider for Server {
    fn contact_destination(&self) -> Option<ContactDestination> {
        Some(ContactDestination {
            address_book: AddressBookId::try_from("book").unwrap(),
            source_class: ContactSourceClass::Personal,
            writable: true,
            write_guard: Some(WriteGuard::Absent),
            supported_fields: ContactFieldSet::from_fields([
                ContactField::Kind,
                ContactField::Name,
                ContactField::Emails,
            ]),
        })
    }

    async fn sync_address_books(
        &self,
        _account: &AccountId,
        _cursor: Option<&SyncState>,
    ) -> ProviderResult<ContactSourceSync<AddressBook>> {
        let mut book = AddressBook::new(
            AddressBookId::try_from("book").unwrap(),
            "Contacts",
            ContactSourceClass::Personal,
        );
        book.is_writable = true;
        Ok(ContactSourceSync::Available {
            sync: ScopeSync::new(
                SyncUpdate::snapshot(
                    vec![book],
                    [ProviderKey::new("book").unwrap()].into_iter().collect(),
                ),
                SyncState::new("books-1"),
            ),
            cursor_recovered: false,
        })
    }

    async fn sync_contacts(
        &self,
        _account: &AccountId,
        _cursor: Option<&SyncState>,
    ) -> ProviderResult<ContactSourceSync<ContactCard>> {
        let cards: Vec<ContactCard> = self.book.0.lock().unwrap().values().cloned().collect();
        if let Some(started) = self.started.lock().unwrap().take() {
            started.send(()).unwrap();
        }
        let release = self.release.lock().unwrap().take();
        if let Some(release) = release {
            let _ = release.await;
            self.parked.store(true, Ordering::SeqCst);
        }
        let present = cards
            .iter()
            .map(|card| ProviderKey::new(card.id.as_str()).unwrap())
            .collect();
        Ok(ContactSourceSync::Available {
            sync: ScopeSync::new(
                SyncUpdate::snapshot(cards, present),
                SyncState::new("contacts-1"),
            ),
            cursor_recovered: false,
        })
    }

    async fn fetch_contact(
        &self,
        _account: &AccountId,
        contact: &ContactId,
    ) -> ProviderResult<ContactCard> {
        if self.unreadable_after && self.parked.load(Ordering::SeqCst) {
            return Err(ProviderError::retryable("contact fetch unavailable"));
        }
        self.book
            .0
            .lock()
            .unwrap()
            .get(contact.as_str())
            .cloned()
            .ok_or_else(|| ProviderError::conflict("no such contact"))
    }

    async fn create_contact(
        &self,
        _account: &AccountId,
        draft: &ContactDraft,
    ) -> ProviderResult<ContactWriteReceipt> {
        let mut book = self.book.0.lock().unwrap();
        let id = format!("c{}", book.len() + 2);
        let name = draft.card.name.as_ref().and_then(|n| n.full.clone());
        book.insert(id.clone(), card(&id, name.as_deref().unwrap_or("")));
        Ok(ContactWriteReceipt::new(
            ContactId::try_from(id.as_str()).unwrap(),
        ))
    }

    async fn patch_contact(
        &self,
        _account: &AccountId,
        base: &ContactCard,
        _patch: &ContactPatch,
    ) -> ProviderResult<ContactWriteReceipt> {
        self.book.0.lock().unwrap().insert(
            base.id.as_str().to_owned(),
            card(base.id.as_str(), "Edited"),
        );
        Ok(ContactWriteReceipt::new(base.id.clone()))
    }

    async fn delete_contact(&self, _account: &AccountId, base: &ContactCard) -> ProviderResult<()> {
        self.book.0.lock().unwrap().remove(base.id.as_str());
        Ok(())
    }
}

fn account() -> AccountId {
    AccountId::try_from("account-1").unwrap()
}

fn draft(name: &str) -> ContactDraft {
    ContactDraft {
        address_book: AddressBookId::try_from("book").unwrap(),
        card: card("ignored", name),
    }
}

async fn name_of(engine: &Engine, id: &str) -> Option<String> {
    engine
        .contact_card(&account(), &ContactId::try_from(id).unwrap())
        .await
        .unwrap()
        .and_then(|card| card.name.and_then(|n| n.full))
}

/// A synced engine and a pass over the contact scope that has read the book and is parked.
async fn parked(
    book: &Book,
    unreadable_after: bool,
) -> (Arc<Engine>, oneshot::Sender<()>, JoinHandle<()>) {
    let engine = Arc::new(Engine::open_in_memory().unwrap());
    engine
        .sync_contacts(&Server::open(book), &account())
        .await
        .unwrap();
    let (release, held) = oneshot::channel();
    let (started, wait) = oneshot::channel();
    let provider = Server {
        started: Mutex::new(Some(started)),
        release: Mutex::new(Some(held)),
        unreadable_after,
        ..Server::open(book)
    };
    let holder = {
        let engine = Arc::clone(&engine);
        tokio::spawn(async move {
            engine.sync_contacts(&provider, &account()).await.unwrap();
        })
    };
    wait.await.unwrap();
    (engine, release, holder)
}

#[tokio::test]
async fn a_create_that_met_a_stale_sync_is_in_the_store_once_that_sync_ends() {
    let book = Book::holding_ada();
    let (engine, release, holder) = parked(&book, false).await;
    let write = engine
        .create_contact(
            &Server::open(&book),
            &account(),
            "create-1",
            &draft("Grace"),
        )
        .await
        .unwrap();
    assert!(matches!(write.reconciled, ContactReconciled::Busy));
    assert_eq!(name_of(&engine, "c3").await, None);

    release.send(()).unwrap();
    holder.await.unwrap();
    assert_eq!(name_of(&engine, "c3").await.as_deref(), Some("Grace"));
}

#[tokio::test]
async fn an_edit_that_met_a_stale_sync_is_in_the_store_once_that_sync_ends() {
    let book = Book::holding_ada();
    let (engine, release, holder) = parked(&book, false).await;
    let base = engine
        .contact_card(&account(), &ContactId::try_from("c1").unwrap())
        .await
        .unwrap()
        .unwrap();
    let write = engine
        .patch_contact(
            &Server::open(&book),
            &account(),
            "patch-1",
            &base,
            &ContactPatch::default(),
        )
        .await
        .unwrap();
    assert!(matches!(write.reconciled, ContactReconciled::Busy));

    release.send(()).unwrap();
    holder.await.unwrap();
    assert_eq!(name_of(&engine, "c1").await.as_deref(), Some("Edited"));
}

#[tokio::test]
async fn a_delete_that_met_a_stale_sync_is_in_the_store_once_that_sync_ends() {
    let book = Book::holding_ada();
    let (engine, release, holder) = parked(&book, false).await;
    let base = engine
        .contact_card(&account(), &ContactId::try_from("c1").unwrap())
        .await
        .unwrap()
        .unwrap();
    let write = engine
        .delete_contact(&Server::open(&book), &account(), "delete-1", &base)
        .await
        .unwrap();
    assert!(matches!(write.reconciled, ContactReconciled::Busy));
    assert!(name_of(&engine, "c1").await.is_some());

    release.send(()).unwrap();
    holder.await.unwrap();
    assert_eq!(name_of(&engine, "c1").await, None);
}

#[tokio::test]
async fn two_writes_during_one_stale_sync_both_land() {
    let book = Book::holding_ada();
    let (engine, release, holder) = parked(&book, false).await;
    for name in ["Grace", "Alan"] {
        let write = engine
            .create_contact(&Server::open(&book), &account(), name, &draft(name))
            .await
            .unwrap();
        assert!(matches!(write.reconciled, ContactReconciled::Busy));
    }

    release.send(()).unwrap();
    holder.await.unwrap();
    assert_eq!(name_of(&engine, "c3").await.as_deref(), Some("Grace"));
    assert_eq!(name_of(&engine, "c4").await.as_deref(), Some("Alan"));
}

#[tokio::test]
async fn a_settling_read_that_fails_ends_the_pass_that_ran_it_without_looping() {
    let book = Book::holding_ada();
    let (engine, release, holder) = parked(&book, true).await;
    engine
        .create_contact(
            &Server::open(&book),
            &account(),
            "create-1",
            &draft("Grace"),
        )
        .await
        .unwrap();

    release.send(()).unwrap();
    holder.await.unwrap();
    assert_eq!(name_of(&engine, "c3").await, None);

    // The debt went with the failed read; the next ordinary sync brings the card.
    engine
        .sync_contacts(&Server::open(&book), &account())
        .await
        .unwrap();
    assert_eq!(name_of(&engine, "c3").await.as_deref(), Some("Grace"));
}

#[tokio::test]
async fn a_write_with_a_free_scope_reconciles_at_once() {
    let book = Book::holding_ada();
    let engine = Engine::open_in_memory().unwrap();
    let provider = Server::open(&book);
    engine.sync_contacts(&provider, &account()).await.unwrap();
    let write = engine
        .create_contact(&provider, &account(), "create-1", &draft("Grace"))
        .await
        .unwrap();
    assert!(matches!(write.reconciled, ContactReconciled::Applied(_)));
    assert_eq!(name_of(&engine, "c3").await.as_deref(), Some("Grace"));
}
