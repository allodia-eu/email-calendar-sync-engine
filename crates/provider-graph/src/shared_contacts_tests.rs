//! The shared-*contacts* probe: the contacts provider's half of shared-store discovery.
//!
//! Same contract as the mail probe (`shared_tests.rs`), on the folder a contacts sync of that
//! mailbox reads first: `GET /users/{address}/contactFolders/contacts?$select=id`. Every body
//! is a capture from a real tenant, scrubbed per `tests/fixtures/README.md`; the `403` is the
//! mail probe's capture, since the test tenant grants this route.

use engine_core::{error::FailureClass, sync::SearchDomain};
use engine_provider::{Provider, SharedAccounts, StoreDomains};

use super::*;
use crate::{
    GraphContactProvider,
    test_support::{FakeRoute, fake_client_fallible, json},
};

const PROBE_OK: &str = include_str!("../tests/fixtures/contacts/shared_contacts_probe.json");
const OWN: &str = include_str!("../tests/fixtures/contacts/own_contacts_probe.json");
const INVALID_USER: &str =
    include_str!("../tests/fixtures/error/shared_contacts_invalid_user.json");
const ACCESS_DENIED: &str =
    include_str!("../tests/fixtures/error/shared_mailbox_access_denied.json");

const SHARED: &str = "shared@example.test";
const SHARED_ROUTE: &str = "/users/shared@example.test/contactFolders/contacts?$select=id";
const OWN_ROUTE: &str = "/me/contactFolders/contacts?$select=id";

fn client(shared: FakeRoute, own: FakeRoute) -> GraphClient {
    fake_client_fallible(vec![(SHARED_ROUTE, shared), (OWN_ROUTE, own)])
}

async fn class_when_probe_answers(status: u16, body: &str) -> FailureClass {
    let client = client(Err((status, json(body))), Ok(json(OWN)));
    resolve_contacts(&client, SHARED).await.unwrap_err().class()
}

#[tokio::test]
async fn contacts_the_credential_can_open_resolve_as_a_contacts_store() {
    let client = client(Ok(json(PROBE_OK)), Ok(json(OWN)));
    let resolved = resolve_contacts(&client, SHARED).await.unwrap();
    assert_eq!(resolved.handle.as_str(), SHARED);
    assert_eq!(resolved.address.as_deref(), Some(SHARED));
    assert_eq!(resolved.domains, StoreDomains::of(SearchDomain::Contacts));
}

#[tokio::test]
async fn the_credentials_own_contacts_are_refused_under_any_address() {
    // Observed: the default contacts folder's id differs between `/me` and the shared
    // mailbox, and is the same through `/me` and `/users/{own address}` in any case.
    let own_again = json(&PROBE_OK.replace("contacts-shared-default", "contacts-own-default"));
    let err = resolve_contacts(&client(Ok(own_again), Ok(json(OWN))), SHARED)
        .await
        .unwrap_err();
    assert_eq!(err.class(), FailureClass::Permanent);
    assert!(err.detail().contains("own"), "{err}");
}

#[tokio::test]
async fn a_404_is_not_resolvable_and_a_403_is_a_grant_shortfall() {
    assert_eq!(
        class_when_probe_answers(404, INVALID_USER).await,
        FailureClass::Permanent
    );
    assert_eq!(
        class_when_probe_answers(403, ACCESS_DENIED).await,
        FailureClass::Authentication
    );
}

#[tokio::test]
async fn a_throttled_probe_is_never_read_as_no_such_store() {
    let throttled = json(r#"{"error":{"code":"TooManyRequests","message":"slow down"}}"#);
    let err = resolve_contacts(&client(Err((429, throttled)), Ok(json(OWN))), SHARED)
        .await
        .unwrap_err();
    assert_ne!(err.class(), FailureClass::Permanent);
}

#[tokio::test]
async fn the_personal_contacts_provider_resolves_by_address_and_cannot_list() {
    let provider = GraphContactProvider::personal(client(Ok(json(PROBE_OK)), Ok(json(OWN))));
    assert_eq!(
        provider.connection_info().capabilities.shared_accounts(),
        SharedAccounts::ByAddress
    );
    assert_eq!(
        provider.list_shared_accounts().await.unwrap_err().class(),
        FailureClass::InvalidState
    );
    let resolved = provider.resolve_shared_account(SHARED).await.unwrap();
    assert_eq!(resolved.domains, StoreDomains::of(SearchDomain::Contacts));
}

#[tokio::test]
async fn a_tenant_source_belongs_to_no_mailbox_and_resolves_nothing() {
    for provider in [
        GraphContactProvider::directory(client(Ok(json(PROBE_OK)), Ok(json(OWN)))),
        GraphContactProvider::organizational(client(Ok(json(PROBE_OK)), Ok(json(OWN)))),
    ] {
        assert_eq!(
            provider.connection_info().capabilities.shared_accounts(),
            SharedAccounts::Unsupported
        );
        assert_eq!(
            provider
                .resolve_shared_account(SHARED)
                .await
                .unwrap_err()
                .class(),
            FailureClass::InvalidState
        );
    }
}

/// Bound to the shared mailbox, the personal provider reads and writes under
/// `/users/{address}`, never `/me`: the folder list, the delta and a create.
mod bound {
    use engine_core::{
        contact::{ContactCard, ContactDraft, ContactEmail, ContactProperty, PropertyId},
        ids::{AccountId, AddressBookId, ContactId},
        membership::Memberships,
    };
    use engine_provider::{ContactSourceSync, ContactsProvider};
    use serde_json::json as value;

    use super::*;
    use crate::test_support::{capturing_server, fake_client, retry, tls, user_agent};

    fn account() -> AccountId {
        AccountId::try_from("shared-store").unwrap()
    }

    #[tokio::test]
    async fn the_folder_list_and_the_delta_are_the_shared_mailboxs() {
        let client = fake_client(vec![
            (
                "/users/shared@example.test/contactFolders?",
                value!({ "value": [] }),
            ),
            (
                "/users/shared@example.test/contacts/delta",
                value!({ "value": [], "@odata.deltaLink": "https://graph.test/next" }),
            ),
        ])
        .with_principal(MailboxPrincipal::user(SHARED).unwrap());
        let provider = GraphContactProvider::personal(client);
        let books = provider.sync_address_books(&account(), None).await.unwrap();
        assert!(matches!(books, ContactSourceSync::Available { .. }));
        let cards = provider.sync_contacts(&account(), None).await.unwrap();
        assert!(matches!(cards, ContactSourceSync::Available { .. }));
    }

    #[tokio::test]
    async fn a_create_posts_to_the_shared_mailbox() {
        let (base, captured) = capturing_server("201 Created", r#"{"id":"created-1"}"#);
        let client = GraphClient::with_base("token", base, tls(), &retry(), &user_agent())
            .unwrap()
            .with_principal(MailboxPrincipal::user(SHARED).unwrap());
        let provider = GraphContactProvider::personal(client);
        let book = AddressBookId::try_from("graph-personal-root").unwrap();
        let mut card = ContactCard::new(
            ContactId::try_from("ignored").unwrap(),
            Memberships::of_one(book.clone()),
        );
        card.emails.insert(
            PropertyId::new("work").unwrap(),
            ContactProperty::new(ContactEmail::new("ada@example.test")),
        );
        let draft = ContactDraft {
            address_book: book,
            card,
        };
        provider.create_contact(&account(), &draft).await.unwrap();
        let request = captured
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        assert!(
            request.starts_with("POST /users/shared@example.test/contacts "),
            "{request}"
        );
    }
}
