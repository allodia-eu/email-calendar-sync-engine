//! Shared address books over the **captured** answers of the Stalwart harness
//! (`tests/fixtures/shared-*.xml`), each from the request this crate sends: alice reaches the
//! `support` group's book and one of dave's, and bob's address-book home refuses her `403`.

use std::sync::Arc;

use engine_core::sync::SearchDomain;
use engine_provider::{IgnoreConnectSteps, StoreDomains};

use super::*;
use crate::{
    CardDavProvider,
    request::{ADDRESS_BOOK_LIST_PROPFIND, DELEGATION_PROPFIND, PRINCIPAL_DESCRIPTION_PROPFIND},
    test_support::{Replay, ok, status},
};

const STALWART: &str = "http://127.0.0.1:18080";

fn fixture(name: &str) -> String {
    let dir = env!("CARGO_MANIFEST_DIR");
    std::fs::read_to_string(format!("{dir}/tests/fixtures/{name}")).expect("fixture")
}

#[tokio::test]
async fn the_principals_whose_address_book_homes_answer_are_offered_holding_contacts() {
    let exec = Arc::new(
        Replay::new(vec![
            ok(&fixture("shared-delegation-stalwart.xml")),
            ok(&fixture("shared-principals-stalwart.xml")),
            // In principal order: bob's home refuses, dave's and the group's list a book.
            status(403, ""),
            ok(&fixture("shared-books-stalwart-dave.xml")),
            ok(&fixture("shared-books-stalwart-support.xml")),
        ])
        .with_home(&format!("{STALWART}/")),
    );
    let me = format!("{STALWART}/dav/pal/alice%40test.local/");
    let stores = list_shared(exec.as_ref(), Some(&me)).await.unwrap();
    assert_eq!(
        stores
            .iter()
            .map(|store| store.address.as_deref())
            .collect::<Vec<_>>(),
        [Some("dave@test.local"), Some("support@test.local")]
    );
    for store in &stores {
        assert_eq!(store.domains, StoreDomains::of(SearchDomain::Contacts));
    }

    // Each candidate's address-book home is asked, never its calendar home, and alice's own
    // is never asked at all.
    let asked: Vec<(String, String)> = exec
        .reads()
        .iter()
        .map(|(_, href, _, body)| (href.clone(), body.clone()))
        .collect();
    assert_eq!(
        asked,
        [
            (me.clone(), DELEGATION_PROPFIND.to_owned()),
            (
                format!("{STALWART}/dav/pal/"),
                PRINCIPAL_DESCRIPTION_PROPFIND.to_owned()
            ),
            (
                format!("{STALWART}/dav/card/bob%40test.local/"),
                ADDRESS_BOOK_LIST_PROPFIND.to_owned()
            ),
            (
                format!("{STALWART}/dav/card/dave%40test.local/"),
                ADDRESS_BOOK_LIST_PROPFIND.to_owned()
            ),
            (
                format!("{STALWART}/dav/card/support%40test.local/"),
                ADDRESS_BOOK_LIST_PROPFIND.to_owned()
            ),
        ]
    );
}

#[tokio::test]
async fn a_provider_that_knows_no_principal_cannot_look() {
    let exec = Replay::new(Vec::new());
    let error = list_shared(&exec, None).await.unwrap_err();
    assert_eq!(
        error.class(),
        engine_core::error::FailureClass::InvalidState,
        "{error:?}"
    );
    assert!(exec.reads().is_empty());
}

/// Binding settles on the store's home, and keeps the credential's own principal for listing.
#[tokio::test]
async fn a_bound_connect_settles_on_the_stores_home() {
    let exec = Replay::new(vec![ok(&fixture(
        "shared-book-principal-stalwart-dave.xml",
    ))])
    .with_home(&format!("{STALWART}/"));
    let home = discover_shared_home(
        &exec,
        &format!("{STALWART}/dav/pal/dave%40test.local/"),
        &IgnoreConnectSteps,
    )
    .await
    .unwrap();
    assert_eq!(home.href, format!("{STALWART}/dav/card/dave%40test.local/"));
    assert_eq!(
        home.principal.as_deref(),
        Some(format!("{STALWART}/dav/pal/alice%40test.local/").as_str())
    );
}

/// A principal that names no address-book home fails the connect. It must not fall back to the
/// credential's own principal: that would bind the credential's own book as the store's.
#[tokio::test]
async fn a_principal_naming_no_address_book_home_fails_rather_than_binding_the_users_own() {
    let answer = r#"<?xml version="1.0" encoding="UTF-8"?><D:multistatus xmlns:D="DAV:"><D:response><D:href>/dav/pal/dave%40test.local/</D:href><D:propstat><D:prop><D:current-user-principal><D:href>/dav/pal/alice%40test.local/</D:href></D:current-user-principal></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>"#;
    let exec = Replay::new(vec![ok(answer)]).with_home(&format!("{STALWART}/"));
    let result = discover_shared_home(
        &exec,
        &format!("{STALWART}/dav/pal/dave%40test.local/"),
        &IgnoreConnectSteps,
    )
    .await;
    assert!(result.is_err(), "{result:?}");
    assert_eq!(exec.reads().len(), 1, "alice's own principal was asked");
}

/// What a host drives: a config bound to dave's store connects over the real HTTP client to his
/// address-book home, read-only as he shares it, and the bound provider still lists every store
/// the credential reaches, from the credential's own principal.
#[tokio::test]
async fn a_config_bound_to_a_store_connects_to_its_home_and_still_lists_the_stores() {
    use engine_core::{
        dav_href::{DavHref, HrefContext},
        ids::SharedAccountId,
    };
    use engine_provider::{ContactsProvider, Provider, SharedAccounts};

    use crate::{
        carddav_config::CardDavConfig,
        dav_ids::DavShared,
        test_support::{mock_server_capturing, multistatus, options_response},
        transport::Credentials,
    };

    let refused = "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    let (base, seen) = mock_server_capturing(vec![
        // The bound connect: dave's principal, the probe for the requester, his home's
        // classes, his books.
        multistatus(&fixture("shared-book-principal-stalwart-dave.xml")),
        multistatus(r#"<d:multistatus xmlns:d="DAV:"/>"#),
        options_response("1, 3, addressbook"),
        multistatus(&fixture("shared-books-stalwart-dave.xml")),
        // The listing, from alice's own principal.
        multistatus(&fixture("shared-delegation-stalwart.xml")),
        multistatus(&fixture("shared-principals-stalwart.xml")),
        refused.to_owned(),
        multistatus(&fixture("shared-books-stalwart-dave.xml")),
        multistatus(&fixture("shared-books-stalwart-support.xml")),
    ]);
    let dave = DavHref::collection(
        &format!("{base}/dav/pal/dave%40test.local/"),
        &HrefContext::unbound(),
    )
    .unwrap();
    let config = CardDavConfig::new(
        base,
        Credentials::Basic {
            username: "alice".to_owned(),
            password: "pw".to_owned(),
        },
        engine_http::test_server::user_agent(),
    )
    .with_retry(engine_http::RetryConfig::default())
    .with_shared_account(SharedAccountId::from(DavShared::from(dave)))
    .with_address_book("shared");
    let provider = CardDavProvider::connect(config).await.unwrap();

    // Discovery starts at dave's principal, never at alice's own.
    let first = seen.lock().unwrap()[0]
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned();
    assert!(first.starts_with("PROPFIND /dav/pal/dave"), "{first}");
    let capabilities = provider.connection_info().capabilities;
    assert!(capabilities.contacts());
    assert_eq!(capabilities.shared_accounts(), SharedAccounts::Enumerable);
    assert!(
        provider.contact_destination().is_none(),
        "dave shares his book read-only"
    );
    let stores = provider.list_shared_accounts().await.unwrap();
    assert_eq!(
        stores
            .iter()
            .map(|store| store.address.as_deref())
            .collect::<Vec<_>>(),
        [Some("dave@test.local"), Some("support@test.local")]
    );
}
