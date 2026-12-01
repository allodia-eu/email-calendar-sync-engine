//! Gated live: every personal contact of a real account, read through the Graph adapter with the
//! adapter's full `$select`, its photo brought into the card (`engine_vcard::inline_photos`), and
//! written as vCard 4.0 and 3.0, reads back with every value the vCard carries.
//!
//! **Read only**: nothing is written to the account, so it runs against any account, a
//! Microsoft 365 one included. Nothing the account holds is printed: a failure names the fields,
//! never their values. Skips unless `GRAPH_ACCESS_TOKEN` is set (`Contacts.Read`).
//!
//! ```sh
//! GRAPH_ACCESS_TOKEN="$(cargo run -q --manifest-path tools/graph-oauth/Cargo.toml -- token)" \
//!   cargo test -p provider-graph --test live_contacts_vcard -- --nocapture
//! ```

use engine_core::{
    contact::{ContactCard, VcardVersion},
    ids::{AddressBookId, ContactId, Uid},
    sync::SyncUpdate,
};
use engine_provider::{ContactSourceSync, ContactsProvider};
use engine_vcard::conformance::carried;
use provider_graph::{GraphClient, GraphContactProvider};

mod common;

use common::{account, token};

fn client(token: &str) -> GraphClient {
    GraphClient::connect(
        token,
        &engine_tls::TlsClientConfig::bundled(),
        &engine_http::RetryConfig::default(),
        &engine_http::test_server::user_agent(),
    )
    .expect("client")
}

/// The fields whose values differ between two cards, by name alone.
fn differing(sent: &ContactCard, back: &ContactCard, version: VcardVersion) -> Vec<&'static str> {
    let (sent, back) = (carried(sent, version), carried(back, version));
    sent.keys()
        .chain(back.keys())
        .copied()
        .filter(|field| sent.get(field) != back.get(field))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect()
}

#[tokio::test]
async fn live_graph_contacts_write_as_vcard_with_their_photos() {
    let Some(token) = token() else {
        eprintln!("skipping live_graph_contacts_write_as_vcard: GRAPH_ACCESS_TOKEN unset");
        return;
    };
    let root = GraphContactProvider::personal(client(&token));
    let ContactSourceSync::Available { sync, .. } = root
        .sync_address_books(&account(), None)
        .await
        .expect("list the contact folders")
    else {
        panic!("personal contacts are always available");
    };
    let SyncUpdate::Snapshot { objects: books, .. } = sync.update else {
        panic!("the folder list is a snapshot");
    };
    let (mut contacts, mut photos) = (0, 0);
    for book in &books {
        let provider = if book.id.as_str() == "graph-personal-root" {
            GraphContactProvider::personal(client(&token))
        } else {
            GraphContactProvider::personal_folder(client(&token), book.id.clone())
        };
        let ContactSourceSync::Available { sync, .. } = provider
            .sync_contacts(&account(), None)
            .await
            .expect("the full select is a request Graph takes")
        else {
            panic!("personal contacts are always available");
        };
        let SyncUpdate::Snapshot { objects, .. } = sync.update else {
            panic!("a first read is a snapshot");
        };
        for (index, mut card) in objects.into_iter().enumerate() {
            contacts += 1;
            card.uid = Some(Uid::new(format!("urn:uuid:live-{index}")).unwrap());
            engine_vcard::inline_photos(&provider, &account(), &mut card)
                .await
                .expect("a photo is fetched or known absent");
            if card
                .media
                .values()
                .any(|media| media.value.uri.starts_with("data:image/"))
            {
                photos += 1;
            }
            for version in [VcardVersion::V4, VcardVersion::V3] {
                let text = engine_vcard::write(&card, version).expect("a card with a UID");
                let back = engine_vcard::parse(
                    text.as_str(),
                    ContactId::try_from("/book/card.vcf").unwrap(),
                    AddressBookId::try_from("/book/").unwrap(),
                )
                .expect("the writer's card parses");
                let lost = differing(&card, &back, version);
                assert!(lost.is_empty(), "vCard {version} changed {lost:?}");
            }
        }
    }
    eprintln!(
        "{contacts} contacts in {} folders, {photos} with a photo, carried whole in 4.0 and 3.0",
        books.len()
    );
}
