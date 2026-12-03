//! The adapter under test, behind one face for calendars and address books.

use engine_core::{
    calendar::Event,
    contact::{ContactCard, ContactDraft, ContactField, ContactName, ContactPatch, FieldPatch},
    ids::{AccountId, AddressBookId, CalendarId, ContactId, EventId, Uid},
    membership::Memberships,
    sync::{SyncState, SyncUpdate},
    time::{CalendarDateTime, UtcDateTime},
};
use engine_provider::{
    CalendarSync, CalendarWrites, ContactSourceSync, ContactsProvider, EventDeletion, EventDraft,
    EventEdit, EventPatch, PatchTarget, ProviderError,
};
use provider_caldav::{CalDavConfig, CalDavProvider, CardDavConfig, CardDavProvider, Credentials};

use super::{DISPLAY, Server};

pub enum Inner {
    Event(Event),
    Card(ContactCard),
}

/// One changed object of a pass.
pub struct Item {
    pub id: String,
    pub etag: Option<String>,
    pub inner: Inner,
}

pub struct Synced {
    pub snapshot: bool,
    pub next: String,
    pub changed: Vec<Item>,
    pub removed: Vec<String>,
    pub present: Vec<String>,
    pub recovered: bool,
}

enum Face {
    Cal(CalDavProvider, CalendarId),
    Card(CardDavProvider, AddressBookId),
}

pub struct Rig {
    face: Face,
    account: AccountId,
}

fn stamp() -> UtcDateTime {
    UtcDateTime::new(2026, 6, 20, 8, 0, 0).unwrap()
}

fn credentials(server: &Server) -> Credentials {
    Credentials::Basic {
        username: server.user.clone(),
        password: server.pass.clone(),
    }
}

impl Rig {
    /// Connects to the scratch collection, which must exist.
    pub async fn connect(server: &Server, card: bool) -> Self {
        Self::connect_to(server, card, &server.base, &server.collection(card)).await
    }

    /// [`connect`](Self::connect), through a proxy listening at `addr`.
    pub async fn connect_via(server: &Server, card: bool, addr: &str) -> Self {
        Self::connect_to(
            server,
            card,
            &server.base_via(addr),
            &server.collection(card),
        )
        .await
    }

    /// Connects at `base`, binding the address book named by `book` (any spelling).
    pub async fn connect_to(server: &Server, card: bool, base: &str, book: &str) -> Self {
        let account = AccountId::try_from("href-spelling-live").unwrap();
        let ua = engine_http::test_server::user_agent();
        for attempt in 0..8 {
            let face = if card {
                let config = CardDavConfig::new(base, credentials(server), ua.clone())
                    .with_address_book(book);
                CardDavProvider::connect(config).await.map(|provider| {
                    let book = provider
                        .contact_destination()
                        .expect("the scratch address book is writable")
                        .address_book;
                    Face::Card(provider, book)
                })
            } else {
                let config = CalDavConfig::new(base, credentials(server), ua.clone());
                match CalDavProvider::connect(config).await {
                    Ok(provider) => {
                        let listing = provider
                            .sync_calendars(&account, None)
                            .await
                            .expect("calendars");
                        let SyncUpdate::Snapshot { objects, .. } = listing.sync.update else {
                            panic!("a snapshot");
                        };
                        let id = objects
                            .into_iter()
                            .find(|calendar| calendar.name == DISPLAY)
                            .expect("the scratch calendar is listed")
                            .id;
                        Ok(Face::Cal(provider, id))
                    }
                    Err(err) => Err(err),
                }
            };
            match face {
                Ok(face) => return Self { face, account },
                Err(err) if attempt < 7 => {
                    eprintln!("connect attempt {attempt}: {err}");
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                }
                Err(err) => panic!("connect: {err}"),
            }
        }
        unreachable!()
    }

    /// The collection id the adapter holds.
    pub fn collection(&self) -> String {
        match &self.face {
            Face::Cal(_, id) => id.as_str().to_owned(),
            Face::Card(_, id) => id.as_str().to_owned(),
        }
    }

    /// The scope key the adapter syncs the collection under.
    pub fn scope_key(&self) -> String {
        match &self.face {
            Face::Cal(provider, id) => match provider.event_scope(&self.account, id) {
                engine_core::sync::SyncScope::DavCollection { collection, .. } => {
                    collection.as_str().to_owned()
                }
                other => panic!("{other:?}"),
            },
            Face::Card(provider, _) => match provider.contact_scope(&self.account) {
                engine_core::sync::SyncScope::CardDavAddressBook { address_book, .. } => {
                    address_book.as_str().to_owned()
                }
                other => panic!("{other:?}"),
            },
        }
    }

    /// The id a create of `uid` is minted as, without writing.
    pub fn minted(&self, uid: &str) -> Option<String> {
        match &self.face {
            Face::Cal(provider, calendar) => Some(
                provider
                    .event_href(calendar, &Uid::new(uid).unwrap())
                    .unwrap()
                    .as_str()
                    .to_owned(),
            ),
            Face::Card(..) => None,
        }
    }

    /// Creates an object named by `uid`; returns the receipt's id and ETag.
    pub async fn create(&self, uid: &str) -> (String, Option<String>) {
        match &self.face {
            Face::Cal(provider, calendar) => {
                let receipt = provider
                    .create_event(
                        &self.account,
                        &EventDraft::new(
                            calendar.clone(),
                            Uid::new(uid).unwrap(),
                            "Spelling",
                            CalendarDateTime::utc("2026-06-25T14:00:00".parse().unwrap()),
                            CalendarDateTime::utc("2026-06-25T15:00:00".parse().unwrap()),
                            stamp(),
                        ),
                    )
                    .await
                    .unwrap_or_else(|err| panic!("create {uid:?}: {err}"));
                (
                    receipt.event.as_str().to_owned(),
                    receipt.revisions.etag.map(|etag| etag.as_str().to_owned()),
                )
            }
            Face::Card(provider, book) => {
                let mut card = ContactCard::new(
                    ContactId::try_from("ignored-on-create").unwrap(),
                    Memberships::of_one(book.clone()),
                );
                card.uid = Some(Uid::new(uid).unwrap());
                card.name = Some(ContactName {
                    full: Some("Spelling".to_owned()),
                    ..ContactName::default()
                });
                let receipt = provider
                    .create_contact(
                        &self.account,
                        &ContactDraft {
                            address_book: book.clone(),
                            card,
                        },
                    )
                    .await
                    .unwrap_or_else(|err| panic!("create {uid:?}: {err}"));
                (receipt.contact.as_str().to_owned(), None)
            }
        }
    }

    /// A pass over the collection as the adapter knows it.
    pub async fn sync(&self, cursor: Option<&str>) -> Synced {
        match &self.face {
            Face::Cal(_, calendar) => self.sync_calendar_id(calendar, cursor).await,
            Face::Card(provider, _) => {
                let cursor = cursor.map(SyncState::new);
                let ContactSourceSync::Available {
                    sync,
                    cursor_recovered,
                } = provider
                    .sync_contacts(&self.account, cursor.as_ref())
                    .await
                    .expect("a contact pass")
                else {
                    panic!("unavailable");
                };
                let next = sync.next_cursor.as_str().to_owned();
                match sync.update {
                    SyncUpdate::Snapshot { objects, present } => synced(
                        true,
                        next,
                        cursor_recovered,
                        items_of_cards(objects),
                        &[],
                        present,
                    ),
                    SyncUpdate::Delta {
                        changed, removed, ..
                    } => synced(
                        false,
                        next,
                        cursor_recovered,
                        items_of_cards(changed),
                        &removed,
                        vec![],
                    ),
                }
            }
        }
    }

    /// A calendar pass over the calendar `id` names, in whatever spelling the caller holds it.
    pub async fn sync_calendar_id(&self, id: &CalendarId, cursor: Option<&str>) -> Synced {
        let Face::Cal(provider, _) = &self.face else {
            panic!("a calendar rig");
        };
        let cursor = cursor.map(SyncState::new);
        let sync = provider
            .sync_events(
                &self.account,
                id,
                cursor.as_ref(),
                engine_core::time::Horizon::new(
                    "2000-01-01T00:00:00Z".parse().unwrap(),
                    "2100-01-01T00:00:00Z".parse().unwrap(),
                )
                .unwrap(),
            )
            .await
            .expect("an event pass");
        let next = sync.next_cursor.as_str().to_owned();
        match sync.update {
            SyncUpdate::Snapshot { objects, present } => {
                synced(true, next, false, items_of_events(objects), &[], present)
            }
            SyncUpdate::Delta {
                changed, removed, ..
            } => synced(
                false,
                next,
                false,
                items_of_events(changed),
                &removed,
                vec![],
            ),
        }
    }

    pub fn calendar_id(&self) -> CalendarId {
        match &self.face {
            Face::Cal(_, id) => id.clone(),
            Face::Card(..) => panic!("a calendar rig"),
        }
    }

    /// Edits `item`, naming it by `as_id` when given (an older spelling); returns the receipt's id.
    pub async fn patch(&self, item: &Item, as_id: Option<&str>) -> Result<String, ProviderError> {
        match (&self.face, &item.inner) {
            (Face::Cal(provider, _), Inner::Event(event)) => {
                let mut base = event.clone();
                if let Some(id) = as_id {
                    base.id = EventId::try_from(id).unwrap();
                }
                let edit = EventEdit::new(
                    &base,
                    PatchTarget::Series,
                    EventPatch::new(stamp()).summary("Edited"),
                );
                provider
                    .patch_event(&self.account, &base, &edit)
                    .await
                    .map(|receipt| receipt.event.as_str().to_owned())
            }
            (Face::Card(provider, _), Inner::Card(card)) => {
                let mut base = card.clone();
                if let Some(id) = as_id {
                    base.id = ContactId::try_from(id).unwrap();
                }
                let mut patch = ContactPatch::default();
                patch.fields.insert(
                    ContactField::Name,
                    FieldPatch::Set(
                        serde_json::to_value(ContactName {
                            full: Some("Edited".to_owned()),
                            ..ContactName::default()
                        })
                        .unwrap(),
                    ),
                );
                provider
                    .patch_contact(&self.account, &base, &patch)
                    .await
                    .map(|receipt| receipt.contact.as_str().to_owned())
            }
            _ => panic!("the wrong kind of item"),
        }
    }

    pub async fn delete(&self, item: &Item, as_id: Option<&str>) -> Result<(), ProviderError> {
        match (&self.face, &item.inner) {
            (Face::Cal(provider, _), Inner::Event(event)) => {
                let mut base = event.clone();
                if let Some(id) = as_id {
                    base.id = EventId::try_from(id).unwrap();
                }
                provider
                    .delete_event(&self.account, Some(&base), &EventDeletion::of(&base))
                    .await
            }
            (Face::Card(provider, _), Inner::Card(card)) => {
                let mut base = card.clone();
                if let Some(id) = as_id {
                    base.id = ContactId::try_from(id).unwrap();
                }
                provider.delete_contact(&self.account, &base).await
            }
            _ => panic!("the wrong kind of item"),
        }
    }
}

fn synced(
    snapshot: bool,
    next: String,
    recovered: bool,
    changed: Vec<Item>,
    removed: &[engine_core::ids::ProviderKey],
    present: impl IntoIterator<Item = engine_core::ids::ProviderKey>,
) -> Synced {
    Synced {
        snapshot,
        next,
        changed,
        removed: removed.iter().map(|key| key.as_str().to_owned()).collect(),
        present: present
            .into_iter()
            .map(|key| key.as_str().to_owned())
            .collect(),
        recovered,
    }
}

fn items_of_events(events: Vec<Event>) -> Vec<Item> {
    events
        .into_iter()
        .map(|event| Item {
            id: event.id.as_str().to_owned(),
            etag: event
                .revisions
                .etag
                .as_ref()
                .map(|etag| etag.as_str().to_owned()),
            inner: Inner::Event(event),
        })
        .collect()
}

fn items_of_cards(cards: Vec<ContactCard>) -> Vec<Item> {
    cards
        .into_iter()
        .map(|card| Item {
            id: card.id.as_str().to_owned(),
            etag: card
                .revisions
                .etag
                .as_ref()
                .map(|etag| etag.as_str().to_owned()),
            inner: Inner::Card(card),
        })
        .collect()
}
