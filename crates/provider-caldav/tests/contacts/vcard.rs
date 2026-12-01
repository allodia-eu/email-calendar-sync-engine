//! The live vCard round trip, run against every harness server with CardDAV (Stalwart,
//! SabreDAV, Nextcloud): Graph contacts, read through the Graph adapter from its fixtures and
//! written by `engine_vcard::write` in each version the book takes, imported, and read back
//! through the book's own sync. What comes back must carry every value that was sent
//! (`engine_vcard::conformance::carried`).
//!
//! What only a real server answers: whether it keeps each property and parameter the writer
//! emits, in both versions, or rewrites one into something the parser reads differently.

use std::collections::{BTreeMap, BTreeSet};

use engine_core::{
    contact::{ContactCard, ContactKind, ContactMember, ContactProperty, PropertyId, VcardVersion},
    ids::{AccountId, AddressBookId, ContactId, Uid},
    sync::SyncUpdate,
};
use engine_provider::{
    ContactSourceSync, ContactsProvider, NewAddressBook, Provider, import::ContactImport,
};
use engine_vcard::conformance::carried;
use futures_util::FutureExt;
use provider_caldav::{CardDavConfig, CardDavProvider, Credentials};

use super::contact_import::{DavServer, remove};

/// The name every scratch book this scenario makes is given, so an interrupted run is swept.
const SCRATCH: &str = "vCard round trip (live suite)";

const GRAPH_FIXTURES: [&str; 2] = [
    include_str!("../../../provider-graph/tests/fixtures/contacts/contact_full.json"),
    include_str!("../../../provider-graph/tests/fixtures/contacts/contact_minimal.json"),
];
const GRAPH_SNAPSHOT: &str =
    include_str!("../../../provider-graph/tests/fixtures/contacts/contacts_delta_snapshot.json");

/// A one-pixel PNG, as `engine_vcard::inline_photos` puts a fetched photo in a card.
const PHOTO: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";

/// The Graph fixtures, each read through the Graph adapter (a loopback server answers its
/// requests with them), given a `UID` as a migration host gives one.
async fn graph_cards(run: &str) -> Vec<ContactCard> {
    let mut bodies: Vec<String> = GRAPH_FIXTURES
        .iter()
        .map(|text| (*text).to_owned())
        .collect();
    let snapshot: serde_json::Value = serde_json::from_str(GRAPH_SNAPSHOT).unwrap();
    bodies.extend(
        snapshot["value"]
            .as_array()
            .unwrap()
            .iter()
            .map(ToString::to_string),
    );
    let replies = bodies
        .iter()
        .map(|body| {
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\
                 Content-Length: {}\r\n\r\n{body}",
                body.len()
            )
        })
        .collect();
    let (base, _) = engine_http::test_server::scripted(replies);
    let client = provider_graph::GraphClient::with_base(
        "loopback-token",
        base,
        &engine_tls::TlsClientConfig::bundled(),
        &engine_http::RetryConfig::default(),
        &engine_http::test_server::user_agent(),
    )
    .unwrap();
    let graph = provider_graph::GraphContactProvider::personal(client);
    let account = AccountId::try_from("graph-fixtures").unwrap();
    let mut cards = Vec::new();
    for (index, body) in bodies.iter().enumerate() {
        let value: serde_json::Value = serde_json::from_str(body).unwrap();
        let id = ContactId::try_from(value["id"].as_str().unwrap()).unwrap();
        let mut card = graph
            .fetch_contact(&account, &id)
            .await
            .expect("Graph fixture");
        card.uid = Some(Uid::new(format!("live-vcard-{run}-{index}@example.com")).unwrap());
        cards.push(card);
    }
    for media in cards[0].media.values_mut() {
        PHOTO.clone_into(&mut media.value.uri);
    }
    let mut group = ContactCard::new(
        ContactId::try_from("group").unwrap(),
        cards[0].address_books.clone(),
    );
    group.uid = Some(Uid::new(format!("live-vcard-{run}-group@example.com")).unwrap());
    group.kind = ContactKind::Group;
    group.name = Some(engine_core::contact::ContactName {
        full: Some("Graph fixtures".into()),
        ..Default::default()
    });
    for (index, card) in cards.iter().enumerate() {
        let uid = card.uid.as_ref().unwrap().as_str();
        group.members.insert(
            PropertyId::new(format!("member-{index}")).unwrap(),
            ContactProperty::new(ContactMember::new(format!("urn:uuid:{uid}"))),
        );
    }
    cards.push(group);
    cards
}

/// The whole scenario: one scratch book per version the server takes.
pub(crate) async fn vcard_round_trip(
    provider: &CardDavProvider,
    account: &AccountId,
    server: &DavServer,
) {
    sweep(provider, account, server).await;
    let run = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("a clock after 1970")
        .as_nanos()
        .to_string();
    for version in [VcardVersion::V4, VcardVersion::V3] {
        let book = provider
            .address_book_collections()
            .expect("CardDAV creates address books")
            .create_address_book(account, &NewAddressBook::new(SCRATCH))
            .await
            .expect("extended MKCOL");
        let outcome = std::panic::AssertUnwindSafe(steps(
            account,
            &book.id,
            server,
            version,
            &format!("{run}-{version}"),
        ))
        .catch_unwind()
        .await;
        remove(server, book.id.as_str()).await;
        if let Err(panic) = outcome {
            std::panic::resume_unwind(panic);
        }
    }
}

async fn steps(
    account: &AccountId,
    book: &AddressBookId,
    server: &DavServer,
    version: VcardVersion,
    run: &str,
) {
    let bound = CardDavProvider::connect(
        CardDavConfig::new(
            server.base.clone(),
            Credentials::Basic {
                username: server.user.clone(),
                password: server.pass.clone(),
            },
            engine_http::test_server::user_agent(),
        )
        .with_address_book(book.as_str()),
    )
    .await
    .expect("connect bound to the scratch book");
    let importer = bound.contact_importer().expect("CardDAV imports cards");
    let limits = importer
        .contact_import_limits(account, book)
        .await
        .expect("limits");
    assert!(
        limits
            .versions()
            .is_none_or(|versions| versions.contains(&version)),
        "the book takes vCard {version}"
    );
    let cards = graph_cards(run).await;
    let batch: Vec<ContactImport> = cards
        .iter()
        .map(|card| {
            let text = engine_vcard::write(card, version).expect("a card with a UID");
            ContactImport::new(text, book.clone())
        })
        .collect();
    for answer in importer.import_contacts(account, &batch).await {
        assert!(!answer.expect("stored").already_there);
    }

    let ContactSourceSync::Available { sync, .. } = bound
        .sync_contacts(account, None)
        .await
        .expect("read the book")
    else {
        panic!("the book is available");
    };
    let SyncUpdate::Snapshot { objects, .. } = sync.update else {
        panic!("a first read is a snapshot");
    };
    let held: BTreeMap<&str, &ContactCard> = objects
        .iter()
        .filter_map(|card| Some((card.uid.as_ref()?.as_str(), card)))
        .collect();
    let mut lost = Vec::new();
    for sent in &cards {
        let uid = sent.uid.as_ref().unwrap().as_str();
        let stored = held.get(uid).unwrap_or_else(|| panic!("{uid} is stored"));
        let (sent_values, stored_values) = (carried(sent, version), carried(stored, version));
        for field in sent_values
            .keys()
            .chain(stored_values.keys())
            .collect::<BTreeSet<_>>()
        {
            let empty = BTreeSet::new();
            let (before, after) = (
                sent_values.get(field).unwrap_or(&empty),
                stored_values.get(field).unwrap_or(&empty),
            );
            if before != after {
                lost.push(format!(
                    "{uid} {field}: sent {:?}, stored {:?}",
                    before.difference(after).collect::<Vec<_>>(),
                    after.difference(before).collect::<Vec<_>>()
                ));
            }
        }
    }
    assert!(
        lost.is_empty(),
        "vCard {version}: the server changed\n{}",
        lost.join("\n")
    );
}

/// Removes every scratch book an interrupted run left behind.
async fn sweep(provider: &CardDavProvider, account: &AccountId, server: &DavServer) {
    let ContactSourceSync::Available { sync, .. } = provider
        .sync_address_books(account, None)
        .await
        .expect("list address books")
    else {
        return;
    };
    let SyncUpdate::Snapshot { objects, .. } = sync.update else {
        return;
    };
    for book in objects.iter().filter(|book| book.name == SCRATCH) {
        remove(server, book.id.as_str()).await;
    }
}
