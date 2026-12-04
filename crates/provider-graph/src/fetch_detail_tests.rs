//! The fields a listing reads at each [`MessageDetail`]: the whole envelope by default, and at
//! [`MessageDetail::Identity`] nothing a person wrote. Exchange reads each message's recipient
//! list for a page that selects one, which made such a page several times slower (`graph.md`).

use std::collections::BTreeSet;

use engine_core::{
    ids::{AccountId, MailboxId},
    sync::{MailboxWindows, SyncState},
};
use engine_provider::{MessageDetail, Provider};
use futures_util::StreamExt;

use crate::{
    GraphProvider,
    normalize::MESSAGE_SELECT,
    test_support::{RequestLog, fake_client_logged, json},
};

const SNAPSHOT: &str = include_str!("../tests/fixtures/mail/messages_delta_snapshot.json");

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
    let account = AccountId::try_from("acct-1").unwrap();
    let mut stream = provider.stream_email(&account, cursor, MailboxWindows::default(), 0, 0);
    while let Some(chunk) = stream.next().await {
        chunk.unwrap();
    }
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
    let cursor = SyncState::new("https://graph.test/me/mailFolders/folder-inbox/delta-token-1");
    list(&provider, Some(&cursor)).await;
    let urls = urls(&log);
    assert_eq!(urls.len(), 2, "the delta, then the re-read");
    assert_eq!(select(&urls[1]), set(IDENTITY));
}
