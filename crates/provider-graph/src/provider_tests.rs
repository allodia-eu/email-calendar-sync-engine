//! Unit tests for the Graph [`Provider`] adapter (`super`): its scopes, a message's source, an
//! edit and the sender identity. The message pass has its own (`stream`).

use engine_provider::EmailChunk;
use futures_util::StreamExt;
use serde_json::json as jval;

use super::*;
use crate::test_support::{fake_client, fake_client_fallible, folder_routes, json};

const SNAPSHOT: &str = include_str!("../tests/fixtures/mail/messages_delta_snapshot.json");
const CHANGED_FULL: &str = include_str!("../tests/fixtures/mail/messages_delta_changed_full.json");

fn account() -> AccountId {
    AccountId::try_from("acct-1").unwrap()
}

/// Drains one pass over the whole history from `cursor` into its chunks, so a test asserts
/// the pass's aggregate shape (the intra-pass paging is the adapter's internal detail).
async fn drain(of: &GraphProvider, cursor: Option<&SyncState>, chunk: usize) -> Vec<EmailChunk> {
    let account = account();
    let mut stream = of.stream_email(&account, cursor, MailboxWindows::default(), 0, chunk);
    let mut chunks = Vec::new();
    while let Some(item) = stream.next().await {
        chunks.push(item.unwrap());
    }
    chunks
}

/// The number of messages upserted across a drained pass's chunks.
fn upserted(chunks: &[EmailChunk]) -> usize {
    chunks.iter().map(|c| c.changed.len()).sum()
}

/// A synthetic `messages/delta` page: full messages (each carries `@odata.etag`, so
/// no re-fetch) plus the continuation link that decides whether the pass ends.
fn delta_page(ids: &[&str], link_key: &str, link: &str) -> serde_json::Value {
    let value: Vec<serde_json::Value> = ids
        .iter()
        .map(|id| jval!({ "id": id, "parentFolderId": "folder-inbox", "@odata.etag": "e" }))
        .collect();
    jval!({ "value": value, link_key: link })
}

#[tokio::test]
async fn advertises_per_folder_scopes_and_mail_capability() {
    let folder = MailboxId::try_from("folder-inbox").unwrap();
    let provider = GraphProvider::new(fake_client(vec![]), folder.clone());
    let info = provider.connection_info();
    assert!(info.capabilities.mail());
    // Mutating writes and submission are advertised alongside read/sync.
    assert!(info.capabilities.mail_writes());
    assert!(info.capabilities.submission());
    assert!(info.capabilities.message_source());
    // No keyword reaches the filed copy until one has a category name to go by.
    assert!(!info.capabilities.sent_copy_keywords());
    let named = engine_provider::KeywordName::new(
        engine_core::mail::Keyword::new("project-x").unwrap(),
        "Project X",
    )
    .unwrap();
    let with_names =
        GraphProvider::new(fake_client(vec![]), folder.clone()).with_keyword_names(vec![named]);
    let caps = with_names.connection_info().capabilities;
    assert!(caps.sent_copy_keywords());
    // `sendMail` files the copy a moment after it answers, so they are kept after the send.
    assert!(caps.sent_copy_keywords_deferred());
    // A fixture-fed fake transport speaks neither HTTP nor TLS, so it observes
    // neither version.
    assert_eq!(info.http_version, None);
    assert_eq!(info.tls_version, None);
    // And the mailbox's concurrency ceiling, so a caller draining single fetches (the body
    // warm) overlaps them instead of paying a round trip each.
    assert_eq!(
        info.concurrent_fetches,
        crate::provider::MAX_CONCURRENT_SOURCE_FETCHES
    );
    assert_eq!(
        provider.mailbox_scope(&account()),
        SyncScope::GraphFolderList { account: account() }
    );
    assert_eq!(
        provider.email_scope(&account()),
        SyncScope::GraphFolder {
            account: account(),
            folder,
        }
    );
}

#[tokio::test]
async fn edit_mail_flows_through_the_provider_to_the_write() {
    // The `Provider::edit_mail` wrapper delegates to `crate::mutate`; a delete routed to a
    // 204 (no body) resolves with the target key.
    let target = engine_core::ids::ProviderKey::new("message-write").unwrap();
    let client = fake_client(vec![("/permanentDelete", serde_json::Value::Null)]);
    let provider = GraphProvider::new(client, MailboxId::try_from("folder-inbox").unwrap());
    let receipt = provider
        .edit_mail(&account(), &MailEdit::delete(target.clone()))
        .await
        .unwrap();
    assert_eq!(receipt.message_key, target);
    assert!(format!("{provider:?}").contains("GraphProvider"));
}

#[tokio::test]
async fn syncs_the_folder_list_and_a_message_snapshot_page() {
    let folder = MailboxId::try_from("folder-inbox").unwrap();
    let mut routes = folder_routes();
    routes.push(("messages/delta", Ok(json(SNAPSHOT))));
    let provider = GraphProvider::new(fake_client_fallible(routes), folder);

    let folders = provider.sync_mailboxes(&account(), None).await.unwrap();
    assert!(folders.is_snapshot());

    // The whole-scope drain streams `stream_email`; the single snapshot page holds 3.
    let email = provider.sync_email(&account(), None).await.unwrap();
    assert!(email.is_snapshot());
}

/// Drains the snapshot to a real [`Message`] whose provider key drives the
/// `$value` fetch, mirroring the reading path.
async fn first_snapshot_message(provider: &GraphProvider) -> Message {
    let email = provider.sync_email(&account(), None).await.unwrap();
    match email.update {
        SyncUpdate::Snapshot { objects, .. } => objects.into_iter().next().unwrap(),
        SyncUpdate::Delta { changed, .. } => changed.into_iter().next().unwrap(),
    }
}

#[tokio::test]
async fn fetch_message_source_returns_the_raw_mime_from_the_value_endpoint() {
    // `$value` streams the full RFC 822 MIME, carried here as a raw (string) route.
    const MIME: &str = "From: a@example.com\r\nSubject: Hi\r\n\r\nBody text\r\n";
    let folder = MailboxId::try_from("folder-inbox").unwrap();
    let routes = vec![
        ("messages/delta", json(SNAPSHOT)),
        ("/$value", serde_json::Value::String(MIME.to_owned())),
    ];
    let provider = GraphProvider::new(fake_client(routes), folder);

    let message = first_snapshot_message(&provider).await;
    let raw = provider
        .fetch_message_source(&account(), &message)
        .await
        .unwrap();
    assert_eq!(raw.as_bytes(), MIME.as_bytes());
}

#[tokio::test]
async fn fetch_message_source_errors_when_the_source_is_unavailable() {
    // No `$value` route (the message is gone / not routed) → a classified error,
    // not a panic — so the reading view surfaces "couldn't load" rather than crash.
    let folder = MailboxId::try_from("folder-inbox").unwrap();
    let provider = GraphProvider::new(
        fake_client(vec![("messages/delta", json(SNAPSHOT))]),
        folder,
    );
    let message = first_snapshot_message(&provider).await;
    assert!(
        provider
            .fetch_message_source(&account(), &message)
            .await
            .is_err()
    );
}

/// The full folder + message sync, in path-priority order (most specific first):
/// a delta resume, a changed-id re-fetch, the snapshot, then the folder routes.
fn replay_routes() -> Vec<(&'static str, serde_json::Value)> {
    let mut routes = vec![
        (
            "$deltatoken=",
            json(include_str!(
                "../tests/fixtures/mail/messages_delta_changed.json"
            )),
        ),
        (
            "/me/messages/",
            json(include_str!("../tests/fixtures/mail/message_detail.json")),
        ),
        ("messages/delta", json(SNAPSHOT)),
    ];
    routes.extend(crate::test_support::answered_folder_routes());
    routes
}

#[tokio::test]
async fn end_to_end_against_a_fixture_replay_server() {
    // Drive the whole stack — reqwest transport + URL rebasing + fetch
    // orchestration — over real HTTP against the captured fixtures, no token.
    // Role/field assertions live in the in-process fake tests; this proves the
    // real-HTTP path end to end (every call succeeding is the assertion).
    let base = crate::test_support::replay_server(replay_routes());
    let client = GraphClient::with_base(
        "fake-token",
        base,
        crate::test_support::tls(),
        &crate::test_support::retry(),
        &crate::test_support::user_agent(),
    )
    .unwrap();
    let provider = GraphProvider::new(client, MailboxId::try_from("folder-inbox").unwrap());

    // Folder list (7 well-known GETs + the list) over HTTP.
    assert!(
        provider
            .sync_mailboxes(&account(), None)
            .await
            .unwrap()
            .is_snapshot()
    );
    // The message snapshot, then a delta resumed from its cursor whose partial
    // change is re-fetched (a failed re-fetch would error the call) — following
    // the rebased absolute deltaLink + re-fetch URLs end to end.
    let snapshot = provider.sync_email(&account(), None).await.unwrap();
    assert!(snapshot.is_snapshot());
    let delta = provider
        .sync_email(&account(), Some(&snapshot.next_cursor))
        .await
        .unwrap();
    assert!(!delta.is_snapshot());
}

#[tokio::test]
async fn replay_server_404s_an_unrouted_path() {
    // An unrouted request → the server's 404 → a classified Status error.
    let client = GraphClient::with_base(
        "t",
        crate::test_support::replay_server(vec![]),
        crate::test_support::tls(),
        &crate::test_support::retry(),
        &crate::test_support::user_agent(),
    )
    .unwrap();
    assert!(client.get(&client.url("/me/nope")).await.is_err());
}

/// The one URL this read may send. The fake routes by substring and errors on a miss,
/// so keying the route on the whole path **is** the request assertion: a `$select` that
/// dropped `displayName` would return a user resource with no name in it and read as
/// "the server holds none", which is indistinguishable from a correct empty answer.
const IDENTITY_URL: &str = "/me?$select=displayName,mail,userPrincipalName";

const ME_IDENTITY: &str = include_str!("../tests/fixtures/mail/me_identity.json");

#[tokio::test]
async fn the_captured_principal_yields_one_identity_out_of_a_full_default_payload() {
    // The bytes a real personal account returned. `$select` is acknowledged in
    // `@odata.context` and **not applied** (measured, `graph.md`), so what actually arrives is
    // every default `user` property: `ageGroup`, `businessPhones`, `givenName`, `preferredLanguage`
    // and the rest. The normalizer has to pick its three out of that and ignore the noise,
    // which the hand-written three-field cases above cannot show.
    let client = fake_client(vec![(IDENTITY_URL, json(ME_IDENTITY))]);
    let provider = GraphProvider::new(client, MailboxId::try_from("inbox").unwrap());

    let identities = provider.sender_identities(&account()).await.unwrap();

    assert_eq!(identities.len(), 1);
    assert_eq!(identities[0].address.email, "testuser@example.test");
    assert_eq!(identities[0].address.name.as_deref(), Some("Test User"));
}

#[tokio::test]
async fn the_sender_identity_is_read_from_the_mailbox_principal() {
    let client = fake_client(vec![(
        IDENTITY_URL,
        jval!({
            "displayName": "Alice Smith",
            "mail": "alice@example.com",
            "userPrincipalName": "alice@tenant.example.test"
        }),
    )]);
    let provider = GraphProvider::new(client, MailboxId::try_from("inbox").unwrap());

    let identities = provider.sender_identities(&account()).await.unwrap();

    assert_eq!(identities.len(), 1, "one principal, one identity");
    assert_eq!(identities[0].address.name.as_deref(), Some("Alice Smith"));
    assert_eq!(identities[0].address.email, "alice@example.com");
}

#[tokio::test]
async fn a_shared_mailbox_reads_its_own_identity_not_the_signed_in_user() {
    // Each mailbox is a separate engine account differing only by its principal
    // (`crate::MailboxPrincipal`), so the name must follow the principal — otherwise
    // every shared mailbox would be labelled with the delegate's own name.
    let client = fake_client(vec![(
        "/users/info@example.org?$select=displayName",
        jval!({ "displayName": "Info Desk", "mail": "info@example.org" }),
    )])
    .with_principal(crate::MailboxPrincipal::user("info@example.org").unwrap());
    let provider = GraphProvider::new(client, MailboxId::try_from("inbox").unwrap());

    let identities = provider.sender_identities(&account()).await.unwrap();

    assert_eq!(identities[0].address.name.as_deref(), Some("Info Desk"));
}

#[test]
fn graph_advertises_a_read_only_directory_name() {
    // A host reads this to decide whether to draw an editor. Claiming `Writable` here
    // would offer an edit only a tenant administrator can make.
    let provider = GraphProvider::new(fake_client(vec![]), MailboxId::try_from("inbox").unwrap());
    assert_eq!(
        provider.connection_info().capabilities.sender_identities(),
        Some(IdentityControls::ReadOnly)
    );
}

#[path = "provider_stream_tests.rs"]
mod stream;
