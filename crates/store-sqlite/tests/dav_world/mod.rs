//! A store holding every kind of DAV row, under the ids three servers hand out.
//!
//! Built only through the store's own API, so the rows are the ones the engine writes. The
//! upgrade test opens the file recorded from it (`tests/fixtures/dav_before_href_migration.db`);
//! the sentinel test builds it afresh and rewinds the schema version to run the step again.
//!
//! Accounts: `stalwart` and `sabre` are CalDAV and CardDAV; `jmap` is not, and holds ids that
//! would change if the migration reached it.

use core::time::Duration;
use std::collections::BTreeSet;

use engine_core::{
    calendar::{Calendar, Event, Participant},
    contact::{
        AddressBook, ContactCard, ContactDraft, ContactName, ContactPatch, ContactSourceClass,
    },
    ids::{
        AccountId, AddressBookId, CalendarId, ContactId, DavCollectionId, EventId, PersonId,
        ProviderKey, Uid,
    },
    membership::Memberships,
    people::{PeopleSnapshot, Person, PersonSourceId, SourcedValue},
    search_index::{OwnerAddresses, project_event},
    sync::{JmapDataType, SyncObject, SyncScope, SyncState, SyncUpdate},
    time::{CalendarDateTime, LocalDateTime, UtcDateTime},
    write::{IdempotencyKey, PendingOp, PendingOpKind, ResourceKey},
};
use engine_provider::{EventDeletion, EventDraft, EventEdit, EventPatch, PatchTarget};
use engine_store::{
    ApplyBatch, CachedContactPhoto, ContactSourceAvailability, ContactStore, DerivedWrite,
    LeaseRequest, ManualClock, OccurrenceRow, Store, TzdataVersion, WorkerId,
};
use store_sqlite::SqliteStore;

/// How one account's server spells the ids it lists.
pub(crate) struct Server {
    pub(crate) account: &'static str,
    pub(crate) calendar: &'static str,
    pub(crate) book: &'static str,
    /// Event names as the listing spells them, with the engine's own spelling of the same name
    /// beside it where a write returned it first.
    pub(crate) events: &'static [(&'static str, Option<&'static str>)],
    pub(crate) cards: &'static [(&'static str, Option<&'static str>)],
}

pub(crate) const SERVERS: [Server; 2] = [
    Server {
        account: "stalwart",
        calendar: "/dav/cal/carol%40test.local/default/",
        book: "/dav/card/carol%40test.local/default/",
        events: &[
            (
                "/dav/cal/carol%40test.local/default/plus+eq=.ics",
                Some("/dav/cal/carol@test.local/default/plus%2Beq%3D.ics"),
            ),
            ("/dav/cal/carol%40test.local/default/q!$&'*,;.ics", None),
            ("/dav/cal/carol%40test.local/default/meeting.ics", None),
        ],
        cards: &[
            (
                "/dav/card/carol%40test.local/default/ann+lee.vcf",
                Some("/dav/card/carol@test.local/default/ann%2Blee.vcf"),
            ),
            ("/dav/card/carol%40test.local/default/bob.vcf", None),
        ],
    },
    Server {
        account: "sabre",
        calendar: "/calendars/alice@test.local/work/",
        book: "/addressbooks/alice@test.local/contacts/",
        events: &[
            (
                "/calendars/alice@test.local/work/a%2bb.ics",
                Some("/calendars/alice@test.local/work/a%2Bb.ics"),
            ),
            ("/calendars/alice@test.local/work/caf%c3%a9.ics", None),
            ("/calendars/alice@test.local/work/plain.ics", None),
        ],
        cards: &[
            (
                "/addressbooks/alice@test.local/contacts/jos%c3%a9.vcf",
                Some("/addressbooks/alice@test.local/contacts/jos%C3%A9.vcf"),
            ),
            ("/addressbooks/alice@test.local/contacts/eve.vcf", None),
        ],
    },
];

/// The one id held by the account that is not DAV; it is not canonical, and must stay as it is.
pub(crate) const NOT_DAV_EVENT: &str = "/not-dav/a%2bb.ics";

fn account(name: &str) -> AccountId {
    AccountId::try_from(name).expect("account")
}

fn lease() -> LeaseRequest {
    LeaseRequest::new(WorkerId::new("w"), Duration::from_mins(5))
}

fn instant(text: &str) -> UtcDateTime {
    text.parse().expect("instant")
}

fn start() -> CalendarDateTime {
    CalendarDateTime::Floating(
        "2026-08-03T09:30:00"
            .parse::<LocalDateTime>()
            .expect("local"),
    )
}

/// Applies one snapshot to `scope`, with derived rows.
async fn apply<T: SyncObject + serde::Serialize + Send + Sync>(
    store: &SqliteStore<ManualClock>,
    account_id: &str,
    scope: &SyncScope,
    objects: Vec<T>,
    derived: &DerivedWrite,
) {
    let claim = store
        .claim_sync_scope(account(account_id), scope, lease())
        .await
        .expect("claim");
    let present: BTreeSet<ProviderKey> = objects.iter().map(|o| o.provider_key().clone()).collect();
    let update = SyncUpdate::snapshot(objects, present);
    store
        .apply_sync_update(
            &claim.lease,
            ApplyBatch::new(&update, derived, &[], &SyncState::new("cursor-1")),
        )
        .await
        .expect("apply");
    store
        .release_sync_scope(claim.lease)
        .await
        .expect("release");
}

/// An event under `id`; one with a body and an ETag when `listed`, one a write left otherwise.
fn event(id: &str, calendar: &str, uid: &str, listed: bool) -> Event {
    let mut event = Event::new(
        EventId::try_from(id).expect("event id"),
        Uid::new(uid).expect("uid"),
        Memberships::of_one(CalendarId::try_from(calendar).expect("calendar id")),
        start(),
    );
    event.title = format!("Event {uid}");
    event
        .participants
        .push(Participant::attendee("guest@example.com"));
    if listed {
        event.raw_ical = Some(engine_core::raw::RawIcal::new(
            "BEGIN:VCALENDAR\r\nEND:VCALENDAR",
        ));
        event.revisions.etag = Some(engine_core::version::ETag::new("\"etag-1\""));
        event.updated = Some(instant("2026-07-01T10:00:00Z"));
    }
    event
}

fn card(id: &str, book: &str, name: &str, listed: bool) -> ContactCard {
    let mut card = ContactCard::new(
        ContactId::try_from(id).expect("contact id"),
        Memberships::of_one(AddressBookId::try_from(book).expect("book id")),
    );
    card.name = Some(ContactName {
        full: Some(name.into()),
        ..ContactName::default()
    });
    if listed {
        card.raw_vcard = Some(engine_core::raw::RawVcard::new("BEGIN:VCARD\r\nEND:VCARD"));
        card.revisions.etag = Some(engine_core::version::ETag::new("\"etag-2\""));
    }
    card
}

fn derived_for(events: &[Event]) -> DerivedWrite {
    let owner = OwnerAddresses::new(["owner@example.com"]);
    let mut derived = DerivedWrite::empty();
    for event in events {
        derived.push_event(project_event(event, &owner));
        derived.occurrences.push(OccurrenceRow {
            event: event.id.key().clone(),
            start: instant("2026-08-03T09:30:00Z"),
            end: instant("2026-08-03T10:30:00Z"),
            recurrence_id: None,
            tzdata_version: TzdataVersion::new("2025b"),
        });
    }
    derived
}

async fn enqueue(
    store: &SqliteStore<ManualClock>,
    account_id: &str,
    key_text: &str,
    kind: PendingOpKind,
    resource: &str,
    payload: serde_json::Value,
) {
    let op = PendingOp::new(
        IdempotencyKey::new(key_text).expect("idempotency key"),
        kind,
        ResourceKey::new(resource).expect("resource key"),
        payload,
    );
    store
        .enqueue_pending_op(account(account_id), op)
        .await
        .expect("enqueue");
}

/// Fills `store` with the world.
pub(crate) async fn build(store: &SqliteStore<ManualClock>) {
    for server in &SERVERS {
        build_server(store, server).await;
    }
    build_not_dav(store).await;
    build_people(store).await;
}

async fn build_server(store: &SqliteStore<ManualClock>, server: &Server) {
    let who = server.account;
    let calendar_scope = SyncScope::DavCollection {
        account: account(who),
        collection: DavCollectionId::try_from(server.calendar).expect("collection"),
    };
    let book_scope = SyncScope::CardDavAddressBook {
        account: account(who),
        address_book: AddressBookId::try_from(server.book).expect("book"),
    };
    // Discovery.
    let calendar = Calendar::new(CalendarId::try_from(server.calendar).expect("id"), "Work");
    apply(
        store,
        who,
        &SyncScope::DavCollectionList {
            account: account(who),
        },
        vec![calendar],
        &DerivedWrite::empty(),
    )
    .await;
    let book = AddressBook::new(
        AddressBookId::try_from(server.book).expect("id"),
        "Contacts",
        ContactSourceClass::Personal,
    );
    apply(
        store,
        who,
        &SyncScope::CardDavAddressBookList {
            account: account(who),
        },
        vec![book],
        &DerivedWrite::empty(),
    )
    .await;
    // Events: the listing's row, and the one a write left under the engine's spelling.
    let mut events = Vec::new();
    for (index, (listed, minted)) in server.events.iter().enumerate() {
        let uid = format!("{who}-{index}@example.com");
        events.push(event(listed, server.calendar, &uid, true));
        if let Some(minted) = minted {
            events.push(event(minted, server.calendar, &uid, false));
        }
    }
    let derived = derived_for(&events);
    apply(store, who, &calendar_scope, events, &derived).await;
    // Cards.
    let mut cards = Vec::new();
    for (index, (listed, minted)) in server.cards.iter().enumerate() {
        let name = format!("{who} contact {index}");
        cards.push(card(listed, server.book, &name, true));
        if let Some(minted) = minted {
            cards.push(card(minted, server.book, &name, false));
        }
    }
    apply(store, who, &book_scope, cards, &DerivedWrite::empty()).await;
    store
        .set_contact_source_availability(&book_scope, &ContactSourceAvailability::Available)
        .await
        .expect("availability");
    // Photos under both spellings of the first card.
    let (listed, minted) = server.cards[0];
    for id in [Some(listed), minted].into_iter().flatten() {
        store
            .put_contact_photo(
                &account(who),
                &ContactId::try_from(id).expect("id"),
                "photo",
                &CachedContactPhoto::new(vec![1, 2, 3], Some("image/png".into()), "fp-1"),
            )
            .await
            .expect("photo");
    }
    build_ops(store, server).await;
}

/// Queued writes: a patch, a delete, a create with an edit of what it creates, and the three
/// contact verbs.
async fn build_ops(store: &SqliteStore<ManualClock>, server: &Server) {
    let who = server.account;
    let (listed, minted) = server.events[0];
    let base = event(
        listed,
        server.calendar,
        &format!("{who}-0@example.com"),
        true,
    );
    let edit = EventEdit::new(
        &base,
        PatchTarget::Series,
        EventPatch::new(instant("2026-07-02T00:00:00Z")),
    );
    let uid = base.uid.as_str().to_owned();
    let resource = format!("event:{uid}");
    enqueue(
        store,
        who,
        "patch",
        PendingOpKind::CalendarPatch,
        &resource,
        serde_json::to_value(&edit).expect("json"),
    )
    .await;
    let delete = EventDeletion::of(&event(
        server.events[1].0,
        server.calendar,
        &format!("{who}-1@example.com"),
        true,
    ));
    enqueue(
        store,
        who,
        "delete",
        PendingOpKind::CalendarDelete,
        &format!("event:{who}-1@example.com"),
        serde_json::to_value(&delete).expect("json"),
    )
    .await;
    // Create, then edit what the create returns (its id is the engine's own spelling).
    let draft = EventDraft::new(
        CalendarId::try_from(server.calendar).expect("calendar"),
        Uid::new(format!("{who}-new@example.com")).expect("uid"),
        "New",
        start(),
        start(),
        instant("2026-07-02T00:00:00Z"),
    );
    enqueue(
        store,
        who,
        "create",
        PendingOpKind::CalendarCreate,
        &format!("event:{who}-new@example.com"),
        serde_json::to_value(&draft).expect("json"),
    )
    .await;
    let minted_id = minted.unwrap_or(listed);
    let created = event(
        minted_id,
        server.calendar,
        &format!("{who}-new@example.com"),
        false,
    );
    let chained = EventEdit::new(
        &created,
        PatchTarget::Series,
        EventPatch::new(instant("2026-07-03T00:00:00Z")),
    );
    enqueue(
        store,
        who,
        "create-edit",
        PendingOpKind::CalendarPatch,
        &format!("event:{who}-new@example.com"),
        serde_json::to_value(&chained).expect("json"),
    )
    .await;
    // Contacts.
    let (card_listed, _) = server.cards[0];
    let draft = ContactDraft {
        address_book: AddressBookId::try_from(server.book).expect("book"),
        card: card(card_listed, server.book, "Drafted", false),
    };
    enqueue(
        store,
        who,
        "contact-create",
        PendingOpKind::ContactCreate,
        &format!("contact-create:{}", server.book),
        serde_json::to_value(&draft).expect("json"),
    )
    .await;
    enqueue(
        store,
        who,
        "contact-patch",
        PendingOpKind::ContactPatch,
        &format!("contact:{card_listed}"),
        serde_json::to_value(ContactPatch::default()).expect("json"),
    )
    .await;
    let delete_id = ContactId::try_from(server.cards[1].0).expect("id");
    enqueue(
        store,
        who,
        "contact-delete",
        PendingOpKind::ContactDelete,
        &format!("contact:{}", delete_id.as_str()),
        serde_json::to_value(&delete_id).expect("json"),
    )
    .await;
}

/// An account that is not DAV, holding an id a migration would change if it reached it.
async fn build_not_dav(store: &SqliteStore<ManualClock>) {
    let scope = SyncScope::JmapType {
        account: account("jmap"),
        data_type: JmapDataType::CalendarEvent,
    };
    let events = vec![event(
        NOT_DAV_EVENT,
        "/not-dav/cal%2bx/",
        "jmap-0@example.com",
        true,
    )];
    let derived = derived_for(&events);
    apply(store, "jmap", &scope, events, &derived).await;
    enqueue(
        store,
        "jmap",
        "jmap-patch",
        PendingOpKind::CalendarPatch,
        "event:jmap-0@example.com",
        serde_json::to_value(EventEdit::new(
            &event(
                NOT_DAV_EVENT,
                "/not-dav/cal%2bx/",
                "jmap-0@example.com",
                true,
            ),
            PatchTarget::Series,
            EventPatch::new(instant("2026-07-02T00:00:00Z")),
        ))
        .expect("json"),
    )
    .await;
}

/// One person made of a Stalwart card, a SabreDAV card and a card of the other account.
async fn build_people(store: &SqliteStore<ManualClock>) {
    let sources: BTreeSet<PersonSourceId> = [
        PersonSourceId::new(
            account("stalwart"),
            ContactId::try_from(SERVERS[0].cards[0].0).expect("id"),
        ),
        PersonSourceId::new(
            account("sabre"),
            ContactId::try_from(SERVERS[1].cards[0].0).expect("id"),
        ),
        PersonSourceId::new(
            account("jmap"),
            ContactId::try_from("people/c1").expect("id"),
        ),
    ]
    .into();
    let person = Person {
        id: PersonId::new(1).expect("person id"),
        display_name: Some("Ann".into()),
        sources: sources.clone(),
        kinds: BTreeSet::new(),
        names: vec![SourcedValue {
            value: "Ann".into(),
            sources: sources.clone(),
        }],
        emails: Vec::new(),
        phones: Vec::new(),
        organizations: Vec::new(),
        titles: Vec::new(),
        is_saved: true,
        is_writable: true,
    };
    let generation = store.contact_sources().await.expect("sources").generation;
    let snapshot = PeopleSnapshot {
        people: vec![person],
        aliases: std::collections::BTreeMap::new(),
        next_id: 2,
    };
    assert!(
        store
            .replace_people(generation, &snapshot)
            .await
            .expect("people")
    );
}
