//! The directory listing: paging, the kind of each mailbox, and the failures that end it.
//!
//! The bodies are captured ones, scrubbed per `tests/fixtures/README.md`; `room`, `equipment`,
//! `linked` and an unknown value are documented but not seen on the test tenant, so those
//! answers are written to the same shape.

use engine_core::error::FailureClass;
use serde_json::json;

use super::*;
use crate::test_support::{FakeRoute, fake_client_fallible, fake_client_logged, json};

const PAGE_1: &str = include_str!("../tests/fixtures/directory/users_page1.json");
const PAGE_2: &str = include_str!("../tests/fixtures/directory/users_page2.json");
const USER: &str = include_str!("../tests/fixtures/directory/purpose_user.json");
const SHARED: &str = include_str!("../tests/fixtures/directory/purpose_shared.json");
const OTHERS: &str = include_str!("../tests/fixtures/directory/purpose_others.json");
const NOT_ENABLED_BODY: &str =
    include_str!("../tests/fixtures/error/shared_mailbox_not_enabled.json");

fn purpose_route(n: u8) -> String {
    format!("/users/00000000-0000-0000-0000-00000000000{n}/mailboxSettings/userPurpose")
}

/// The captured tenant: two pages, five users, one without an address.
fn routes(purposes: Vec<(u8, FakeRoute)>) -> Vec<(String, FakeRoute)> {
    let mut routes: Vec<(String, FakeRoute)> = purposes
        .into_iter()
        .map(|(n, answer)| (purpose_route(n), answer))
        .collect();
    routes.push(("skiptoken=opaque-token-1".into(), Ok(json(PAGE_2))));
    routes.push(("/users?$select=".into(), Ok(json(PAGE_1))));
    routes
}

fn tenant(purposes: Vec<(u8, FakeRoute)>) -> crate::GraphClient {
    let routes = routes(purposes);
    fake_client_fallible(
        routes
            .iter()
            .map(|(k, v)| (k.as_str(), v.clone()))
            .collect(),
    )
}

fn captured() -> Vec<(u8, FakeRoute)> {
    vec![
        (1, Ok(json(USER))),
        (2, Ok(json(SHARED))),
        (4, Err((404, json(NOT_ENABLED_BODY)))),
        (5, Ok(json(OTHERS))),
    ]
}

#[tokio::test]
async fn a_paged_directory_lists_every_mailbox_with_its_kind_and_skips_users_without_an_address() {
    let listed = tenant(captured()).list_mailboxes().await.unwrap();
    let seen: Vec<_> = listed
        .iter()
        .map(|m| (m.address.as_str(), m.display_name.as_deref(), m.kind))
        .collect();
    assert_eq!(
        seen,
        vec![
            (
                "fixture-user@example.test",
                Some("Fixture User"),
                MailboxKind::User
            ),
            (
                "fixture-shared@example.test",
                Some("Fixture Shared"),
                MailboxKind::Shared
            ),
            (
                "fixture-nomailbox@example.test",
                Some("Fixture No Mailbox"),
                MailboxKind::NoMailbox
            ),
            (
                "fixture-others@example.test",
                Some("Fixture Others"),
                MailboxKind::Others
            ),
        ]
    );
}

#[tokio::test]
async fn the_requests_are_gets_that_select_only_what_is_shown_and_ask_each_kind_by_id() {
    let (client, _, log) = fake_client_logged(
        routes(captured())
            .iter()
            .map(|(k, v)| (k.as_str(), v.clone()))
            .collect(),
    );
    client.list_mailboxes().await.unwrap();
    let log = log.lock().unwrap();
    assert!(log.iter().all(|(method, ..)| *method == "GET"));
    let urls: Vec<&str> = log.iter().map(|(_, url, _)| url.as_str()).collect();
    assert_eq!(
        urls[0],
        "https://graph.test/users?$select=id,mail,displayName,userPrincipalName&$top=999"
    );
    assert!(urls[1].contains("skiptoken=opaque-token-1"));
    // One lookup per user with an address (four), none for the user without.
    assert_eq!(urls.len(), 2 + 4);
    assert!(urls.contains(
        &"https://graph.test/users/00000000-0000-0000-0000-000000000001/mailboxSettings/userPurpose"
    ));
    assert!(!urls.iter().any(|url| url.contains("000000000003")));
}

#[tokio::test]
async fn the_documented_kinds_this_tenant_lacked_are_read_and_an_unknown_one_is_unknown() {
    let purpose = |value: &str| Ok(json!({ "value": value }));
    let client = tenant(vec![
        (1, purpose("room")),
        (2, purpose("equipment")),
        (4, purpose("linked")),
        (5, purpose("unknownFutureValue")),
    ]);
    let kinds: Vec<_> = client
        .list_mailboxes()
        .await
        .unwrap()
        .into_iter()
        .map(|m| m.kind)
        .collect();
    assert_eq!(
        kinds,
        [
            MailboxKind::Room,
            MailboxKind::Equipment,
            MailboxKind::Linked,
            MailboxKind::Unknown
        ]
    );
}

#[tokio::test]
async fn an_answer_without_a_value_is_an_unknown_kind() {
    let mut purposes = captured();
    purposes[0].1 = Ok(json!({}));
    let listed = tenant(purposes).list_mailboxes().await.unwrap();
    assert_eq!(listed[0].kind, MailboxKind::Unknown);
}

#[tokio::test]
async fn a_failed_kind_lookup_ends_the_listing_with_its_own_class() {
    for (status, code, class) in [
        (
            403,
            "Authorization_RequestDenied",
            FailureClass::Authentication,
        ),
        (429, "ApplicationThrottled", FailureClass::RateLimited),
        (503, "ServiceUnavailable", FailureClass::Retryable),
        // Only the one code means "no mailbox"; another 404 is not guessed at.
        (404, "ErrorInvalidUser", FailureClass::Permanent),
    ] {
        let mut purposes = captured();
        purposes[1].1 = Err((status, json!({ "error": { "code": code, "message": "m" } })));
        let err = tenant(purposes).list_mailboxes().await.unwrap_err();
        assert_eq!(err.class(), class, "{status}");
    }
}

#[tokio::test]
async fn a_refused_directory_read_is_an_error_not_an_absent_directory() {
    // A bare 401, as `/users/delta` answers, is the credential failing here.
    let client = fake_client_fallible(vec![("/users?$select=", Err((401, json!({}))))]);
    let err = client.list_mailboxes().await.unwrap_err();
    assert_eq!(err.class(), FailureClass::Authentication);
}

#[tokio::test]
async fn a_directory_answer_without_a_value_array_is_a_protocol_error() {
    let client = fake_client_fallible(vec![("/users?$select=", Ok(json!({})))]);
    assert!(client.list_mailboxes().await.is_err());
}

#[test]
fn an_unusable_address_is_skipped() {
    assert!(Entry::of(&json!({ "id": "x", "mail": "not an address" })).is_none());
    assert!(Entry::of(&json!({ "mail": "a@example.test" })).is_none());
    let entry =
        Entry::of(&json!({ "id": "x", "mail": "a@example.test", "displayName": "" })).unwrap();
    assert_eq!(entry.display_name, None);
}

#[test]
fn debug_shows_the_name_and_address_only_where_the_build_shows_values() {
    let entry = DirectoryMailbox::new(
        MailboxAddress::new("a@example.test").unwrap(),
        Some("Fixture Name".into()),
        MailboxKind::User,
    );
    let shown = format!("{entry:?}");
    assert_eq!(
        shown.contains("Fixture Name") || shown.contains("a@example.test"),
        engine_core::redact::SHOWS_VALUES,
        "{shown}"
    );
    assert!(shown.contains("User"));
}
