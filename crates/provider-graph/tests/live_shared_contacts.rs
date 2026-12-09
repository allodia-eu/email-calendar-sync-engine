//! Gated live checks: the contacts of a shared mailbox, opened under `/users/{address}` by a
//! delegate with Full Access, against a real Microsoft 365 tenant.
//!
//! Needs a **work/school** token carrying `Contacts.ReadWrite.Shared` and the address of a
//! mailbox shared with it. Neither is ever written here: the mailbox is somebody's real one.
//!
//! ```sh
//! GRAPH_ACCESS_TOKEN="$(cargo run -q --manifest-path tools/graph-oauth/Cargo.toml \
//!     -- --profile m365 token)" \
//! GRAPH_SHARED_MAILBOX="<a mailbox shared with that account>" \
//!   cargo test -p provider-graph --test live_shared_contacts -- --nocapture --test-threads=1
//! ```
//!
//! **Writes** one contact in the shared mailbox's default folder, named so a stray one is
//! recognisable, and deletes it; a run first deletes any an earlier, failed run left behind.
//!
//! Not covered, because no such share exists on the test tenant: a delegate granted the
//! contacts folder alone, or granted it read-only. Graph's `contactFolder` carries no `canEdit`,
//! so such a delegate learns it from a refused write.

use engine_core::{
    contact::{
        ContactCard, ContactDraft, ContactEmail, ContactName, ContactProperty, NameComponent,
        NameComponentKind, PropertyId,
    },
    error::FailureClass,
    ids::{AccountId, AddressBookId, ContactId},
    membership::Memberships,
    sync::{SearchDomain, SyncState, SyncUpdate},
};
use engine_provider::{
    CalendarWrites, ContactSourceSync, ContactsProvider, Provider, SharedAccounts, StoreDomains,
};
use provider_graph::{GraphCalendarProvider, GraphClient, GraphContactProvider, MailboxPrincipal};

/// What every contact this suite makes is called, so an earlier run's leftover is found.
const NAME_PREFIX: &str = "Live Shared Probe";

fn account() -> AccountId {
    AccountId::try_from("live-shared-contacts").unwrap()
}

fn gated(test: &str) -> Option<(String, String)> {
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let (Some(token), Some(shared)) = (var("GRAPH_ACCESS_TOKEN"), var("GRAPH_SHARED_MAILBOX"))
    else {
        eprintln!(
            "skipping {test}: set GRAPH_ACCESS_TOKEN and GRAPH_SHARED_MAILBOX (work account)"
        );
        return None;
    };
    Some((token, shared))
}

fn client(token: &str, principal: MailboxPrincipal) -> GraphClient {
    GraphClient::for_mailbox(
        token,
        principal,
        &engine_tls::TlsClientConfig::bundled(),
        &engine_http::RetryConfig::default(),
        &engine_http::test_server::user_agent(),
    )
    .expect("client")
}

fn contacts_of(token: &str, principal: MailboxPrincipal) -> GraphContactProvider {
    GraphContactProvider::personal(client(token, principal))
}

/// The shared mailbox's contacts, bound the way a host binds them: through the handle the
/// contacts provider's own resolve handed out.
async fn shared_contacts(token: &str, shared: &str) -> GraphContactProvider {
    let store = contacts_of(token, MailboxPrincipal::Me)
        .resolve_shared_account(shared)
        .await
        .expect("the shared mailbox's contacts resolve");
    contacts_of(token, MailboxPrincipal::shared(&store.handle).unwrap())
}

/// The delegate's own address, read from their own calendar user.
async fn own_address(token: &str) -> String {
    let zone = engine_core::time::TimeZoneId::iana("Europe/Amsterdam").unwrap();
    let addresses = GraphCalendarProvider::new(client(token, MailboxPrincipal::Me), zone)
        .calendar_user_addresses(&account())
        .await
        .expect("the delegate's own calendar user");
    addresses.addresses()[0].clone()
}

/// Every card of `provider`'s default folder, and the cursor that follows them.
async fn snapshot(provider: &GraphContactProvider) -> (Vec<ContactCard>, SyncState) {
    let ContactSourceSync::Available { sync, .. } = provider
        .sync_contacts(&account(), None)
        .await
        .expect("contacts snapshot")
    else {
        panic!("personal contacts are never Unavailable");
    };
    let SyncUpdate::Snapshot { objects, .. } = sync.update else {
        panic!("a first pass is a snapshot");
    };
    (objects, sync.next_cursor)
}

fn named(card: &ContactCard) -> Option<&str> {
    card.name.as_ref().and_then(|name| name.full.as_deref())
}

fn draft(unique: u128) -> ContactDraft {
    let book = AddressBookId::try_from("graph-personal-root").unwrap();
    let mut card = ContactCard::new(
        ContactId::try_from("ignored-on-create").unwrap(),
        Memberships::of_one(book.clone()),
    );
    card.name = Some(ContactName {
        full: Some(format!("{NAME_PREFIX} {unique}")),
        components: vec![
            NameComponent::new(NameComponentKind::Given, "Live"),
            NameComponent::new(NameComponentKind::Surname, format!("Probe{unique}")),
        ],
        ..ContactName::default()
    });
    card.emails.insert(
        PropertyId::new("email-0").unwrap(),
        ContactProperty::new(ContactEmail::new(format!(
            "live-shared-{unique}@example.test"
        ))),
    );
    ContactDraft {
        address_book: book,
        card,
    }
}

#[tokio::test]
async fn live_the_shared_mailboxs_contacts_resolve_and_the_own_ones_never_do() {
    let Some((token, shared)) =
        gated("live_the_shared_mailboxs_contacts_resolve_and_the_own_ones_never_do")
    else {
        return;
    };
    let own = contacts_of(&token, MailboxPrincipal::Me);
    assert_eq!(
        own.connection_info().capabilities.shared_accounts(),
        SharedAccounts::ByAddress
    );
    assert_eq!(
        own.list_shared_accounts().await.unwrap_err().class(),
        FailureClass::InvalidState
    );
    let resolved = own.resolve_shared_account(&shared).await.unwrap();
    assert_eq!(resolved.domains, StoreDomains::of(SearchDomain::Contacts));
    assert_eq!(resolved.address.as_deref(), Some(shared.as_str()));

    // The delegate's own mailbox, under its address and in upper case: the same folder id.
    let mine = own_address(&token).await;
    for address in [mine.clone(), mine.to_uppercase()] {
        let err = own.resolve_shared_account(&address).await.unwrap_err();
        assert_eq!(err.class(), FailureClass::Permanent, "{err}");
    }
    // An address in the shared mailbox's domain that no principal holds.
    let domain = shared.rsplit_once('@').unwrap().1;
    let nobody = format!("live-no-such-mailbox-{}@{domain}", std::process::id());
    let err = own.resolve_shared_account(&nobody).await.unwrap_err();
    assert_eq!(err.class(), FailureClass::Permanent, "{err}");
}

/// Create, read back, delete, through a provider bound to the shared mailbox: the card lands
/// in the shared mailbox's contacts and never in the delegate's own.
#[tokio::test]
async fn live_a_contact_written_to_the_shared_mailbox_is_its_own_and_not_the_delegates() {
    let Some((token, shared)) =
        gated("live_a_contact_written_to_the_shared_mailbox_is_its_own_and_not_the_delegates")
    else {
        return;
    };
    let provider = shared_contacts(&token, &shared).await;
    let (before, _) = snapshot(&provider).await;
    for stray in before
        .iter()
        .filter(|card| named(card).is_some_and(|name| name.starts_with(NAME_PREFIX)))
    {
        provider.delete_contact(&account(), stray).await.unwrap();
    }

    let books = provider.sync_address_books(&account(), None).await.unwrap();
    assert!(matches!(books, ContactSourceSync::Available { .. }));

    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let receipt = provider
        .create_contact(&account(), &draft(unique))
        .await
        .expect("a delegate with Full Access creates in the shared mailbox");
    let (cards, cursor) = snapshot(&provider).await;
    let created = cards
        .iter()
        .find(|card| card.id == receipt.contact)
        .expect("the new card is in the shared mailbox's contacts");
    assert_eq!(
        named(created),
        Some(format!("{NAME_PREFIX} {unique}").as_str())
    );
    assert!(created.is_writable);

    let (own, _) = snapshot(&contacts_of(&token, MailboxPrincipal::Me)).await;
    assert!(
        own.iter().all(|card| card.id != receipt.contact),
        "the delegate's own contacts do not hold it"
    );

    provider.delete_contact(&account(), created).await.unwrap();
    let ContactSourceSync::Available { sync: gone, .. } = provider
        .sync_contacts(&account(), Some(&cursor))
        .await
        .expect("the delta after the delete")
    else {
        panic!("personal contacts are never Unavailable");
    };
    let SyncUpdate::Delta { removed, .. } = gone.update else {
        panic!("a cursor gives a delta");
    };
    assert!(
        removed
            .iter()
            .any(|key| key.as_str() == receipt.contact.as_str()),
        "the delete arrives as a removal"
    );
}
