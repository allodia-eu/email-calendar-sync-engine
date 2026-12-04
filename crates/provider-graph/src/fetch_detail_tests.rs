//! The fields a listing reads at each [`MessageDetail`]: the whole envelope by default, and at
//! [`MessageDetail::Identity`] nothing a person wrote. Exchange reads each message's recipient
//! list for a page that selects one, which made such a page several times slower (`graph.md`).

use std::collections::BTreeSet;

use engine_core::{
    ids::{AccountId, MailboxId},
    sync::{MailboxWindows, SyncState},
};
use engine_provider::{MessageDetail, PassMode, Provider};
use futures_util::StreamExt;

use crate::{
    GraphProvider,
    normalize::MESSAGE_SELECT,
    test_support::{RequestLog, fake_client_logged, json},
};

const SNAPSHOT: &str = include_str!("../tests/fixtures/mail/messages_delta_snapshot.json");
/// The fixture snapshot's `@odata.deltaLink`.
const DELTA_LINK: &str = "https://graph.microsoft.com/v1.0/me/mailFolders('inbox')/messages/delta?$deltatoken=opaque-token-1";

/// What a migration reads: identity, state and the attachment sizes the size estimate needs.
const IDENTITY: &[&str] = &[
    "id",
    "internetMessageId",
    "parentFolderId",
    "receivedDateTime",
    "isRead",
    "isDraft",
    "flag",
    "categories",
    "lastModifiedDateTime",
    "changeKey",
];

fn inbox() -> MailboxId {
    MailboxId::try_from("folder-inbox").unwrap()
}

/// The URL of every request the fake was sent, in order.
fn urls(log: &RequestLog) -> Vec<String> {
    log.lock()
        .unwrap()
        .iter()
        .map(|(_, url, _)| url.clone())
        .collect()
}

/// The fields `url` selects.
fn select(url: &str) -> BTreeSet<String> {
    let select = url.split("$select=").nth(1).expect("a $select");
    let select = select.split('&').next().unwrap();
    select.split(',').map(str::to_owned).collect()
}

fn set(fields: &[&str]) -> BTreeSet<String> {
    fields.iter().map(|&field| field.to_owned()).collect()
}

async fn list(provider: &GraphProvider, cursor: Option<&SyncState>) {
    list_to_end(provider, cursor).await;
}

/// The pass's mode and the cursor it ended at.
async fn list_to_end(
    provider: &GraphProvider,
    cursor: Option<&SyncState>,
) -> (PassMode, SyncState) {
    let account = AccountId::try_from("acct-1").unwrap();
    let mut stream = provider.stream_email(&account, cursor, MailboxWindows::default(), 0, 0);
    let (mut mode, mut last) = (None, None);
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.unwrap();
        mode = Some(chunk.mode);
        last = chunk.advance_to.or(last);
    }
    (mode.expect("a chunk"), last.expect("a cursor"))
}

#[tokio::test]
async fn a_listing_reads_the_whole_envelope_by_default() {
    let (client, _, log) = fake_client_logged(vec![("messages/delta", Ok(json(SNAPSHOT)))]);
    list(&GraphProvider::new(client, inbox()), None).await;
    let urls = urls(&log);
    assert_eq!(urls.len(), 1);
    assert_eq!(select(&urls[0]), set(MESSAGE_SELECT));
}

#[tokio::test]
async fn an_identity_listing_reads_no_addresses_subject_or_preview() {
    let (client, _, log) = fake_client_logged(vec![("messages/delta", Ok(json(SNAPSHOT)))]);
    let provider = GraphProvider::new(client, inbox()).with_message_detail(MessageDetail::Identity);
    list(&provider, None).await;
    let urls = urls(&log);
    assert_eq!(urls.len(), 1);
    assert_eq!(select(&urls[0]), set(IDENTITY));
    assert!(
        urls[0].contains("$expand=attachments($select=size)"),
        "the size estimate needs the attachment sizes"
    );
}

#[tokio::test]
async fn an_identity_listing_re_reads_a_changed_message_at_its_own_detail() {
    // An etag-less entry that names more than state is read whole by id.
    let delta = serde_json::json!({
        "value": [{ "id": "m9", "subject": "x" }],
        "@odata.deltaLink": "https://graph.test/me/mailFolders/folder-inbox/delta-token-2",
    });
    let full = serde_json::json!({ "id": "m9", "parentFolderId": "folder-inbox" });
    let (client, _, log) = fake_client_logged(vec![
        ("delta-token-1", Ok(delta)),
        ("messages/m9?", Ok(full)),
    ]);
    let provider = GraphProvider::new(client, inbox()).with_message_detail(MessageDetail::Identity);
    let cursor = crate::mail_cursor::taken(
        "https://graph.test/me/mailFolders/folder-inbox/delta-token-1",
        MessageDetail::Identity,
    );
    list(&provider, Some(&cursor)).await;
    let urls = urls(&log);
    assert_eq!(urls.len(), 2, "the delta, then the re-read");
    assert_eq!(select(&urls[1]), set(IDENTITY));
}

/// A delta from [`DELTA_LINK`] that changed nothing.
fn quiet_delta() -> serde_json::Value {
    serde_json::json!({
        "value": [],
        "@odata.deltaLink": "https://graph.microsoft.com/v1.0/me/mailFolders('inbox')/messages/delta?$deltatoken=opaque-token-2",
    })
}

fn identity(client: crate::GraphClient) -> GraphProvider {
    GraphProvider::new(client, inbox()).with_message_detail(MessageDetail::Identity)
}

#[tokio::test]
async fn a_full_listing_keeps_the_delta_link_itself_as_its_cursor() {
    // Cursors a host stored before the listing detail existed must go on working.
    let (client, ..) = fake_client_logged(vec![("messages/delta", Ok(json(SNAPSHOT)))]);
    let (_, cursor) = list_to_end(&GraphProvider::new(client, inbox()), None).await;
    assert_eq!(cursor.as_str(), DELTA_LINK);
}

#[tokio::test]
async fn an_identity_cursor_goes_on_at_identity() {
    let (client, ..) = fake_client_logged(vec![("messages/delta", Ok(json(SNAPSHOT)))]);
    let (_, cursor) = list_to_end(&identity(client), None).await;
    let (client, _, log) = fake_client_logged(vec![
        ("opaque-token-1", Ok(quiet_delta())),
        ("messages/delta", Ok(json(SNAPSHOT))),
    ]);
    let (mode, _) = list_to_end(&identity(client), Some(&cursor)).await;
    assert_eq!(mode, PassMode::Additive);
    let urls = urls(&log);
    let (_, path) = DELTA_LINK.split_once("/v1.0").unwrap();
    assert_eq!(urls.len(), 1);
    assert!(
        urls[0].ends_with(path),
        "the delta link itself, as Graph gave it"
    );
}

/// Graph's delta link keeps the fields it was opened with: followed by an adapter at another
/// detail, it would hand a full reader identity-only messages, or the reverse.
#[tokio::test]
async fn a_cursor_taken_at_another_detail_starts_the_listing_over() {
    let (client, ..) = fake_client_logged(vec![("messages/delta", Ok(json(SNAPSHOT)))]);
    let (_, narrow) = list_to_end(&identity(client), None).await;
    let routes = || {
        vec![
            ("opaque-token-1", Ok(quiet_delta())),
            ("messages/delta", Ok(json(SNAPSHOT))),
        ]
    };

    let (client, _, log) = fake_client_logged(routes());
    let (mode, _) = list_to_end(&GraphProvider::new(client, inbox()), Some(&narrow)).await;
    assert_eq!(mode, PassMode::Reconcile, "a snapshot");
    assert_eq!(select(&urls(&log)[0]), set(MESSAGE_SELECT));

    let whole = SyncState::new(DELTA_LINK);
    let (client, _, log) = fake_client_logged(routes());
    let (mode, _) = list_to_end(&identity(client), Some(&whole)).await;
    assert_eq!(mode, PassMode::Reconcile, "a snapshot");
    assert_eq!(select(&urls(&log)[0]), set(IDENTITY));
}
