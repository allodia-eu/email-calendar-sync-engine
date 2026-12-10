//! Offline tests for resolving a message id to the Gmail draft that holds it, so a key
//! taken from a mailbox listing of Drafts replaces or discards its draft.

use engine_core::{error::FailureClass, ids::ProviderKey, mail::MessageMetadata};
use engine_provider::Provider;
use serde_json::{Value, json};

use super::tests::{Log, NOT_FOUND, UPDATED, account, draft};
use crate::{
    provider::GmailProvider,
    test_support::{json, recording_client},
};

/// A `drafts.list` page: each draft's id differs from the id of its message.
pub(super) fn listing(pairs: &[(&str, &str)], next: Option<&str>) -> Value {
    let drafts: Vec<Value> = pairs
        .iter()
        .map(|(d, m)| json!({ "id": d, "message": { "id": m } }))
        .collect();
    match next {
        Some(token) => json!({ "drafts": drafts, "nextPageToken": token }),
        None => json!({ "drafts": drafts }),
    }
}

fn urls(log: &Log, method: &str) -> Vec<String> {
    log.lock()
        .unwrap()
        .iter()
        .filter(|r| r.method == method)
        .map(|r| r.url.clone())
        .collect()
}

#[tokio::test]
async fn saving_over_a_message_id_updates_the_draft_that_holds_it() {
    let (client, log) = recording_client(vec![
        ("PUT /drafts/r-draft-1", Ok(json(UPDATED))),
        ("PUT /drafts/18cmsg", Err((404, json(NOT_FOUND)))),
        (
            "GET /drafts?",
            Ok(listing(
                &[("r-other", "18cx"), ("r-draft-1", "18cmsg")],
                None,
            )),
        ),
    ]);
    let p = GmailProvider::new(client);

    let key = p
        .put_draft(
            &account(),
            &draft(),
            Some(&ProviderKey::new("18cmsg").unwrap()),
            &MessageMetadata::default(),
        )
        .await
        .unwrap()
        .key;

    assert_eq!(key.as_str(), "r-draft-1");
    assert!(
        urls(&log, "PUT")
            .last()
            .unwrap()
            .ends_with("/drafts/r-draft-1")
    );
}

#[tokio::test]
async fn saving_over_a_draft_id_needs_no_lookup() {
    let (client, log) = recording_client(vec![("PUT /drafts/r-draft-1", Ok(json(UPDATED)))]);
    let p = GmailProvider::new(client);

    p.put_draft(
        &account(),
        &draft(),
        Some(&ProviderKey::new("r-draft-1").unwrap()),
        &MessageMetadata::default(),
    )
    .await
    .unwrap();

    assert_eq!(log.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn saving_over_a_key_no_draft_holds_fails_and_creates_nothing() {
    let (client, log) = recording_client(vec![
        ("PUT /drafts/18cmsg", Err((404, json(NOT_FOUND)))),
        ("GET /drafts?", Ok(listing(&[("r-other", "18cx")], None))),
    ]);
    let p = GmailProvider::new(client);

    let err = p
        .put_draft(
            &account(),
            &draft(),
            Some(&ProviderKey::new("18cmsg").unwrap()),
            &MessageMetadata::default(),
        )
        .await
        .unwrap_err();

    assert_eq!(err.class(), FailureClass::Permanent);
    assert_eq!(urls(&log, "POST").len(), 0);
    assert_eq!(urls(&log, "PUT").len(), 1);
}

#[tokio::test]
async fn the_lookup_reads_every_page_of_drafts() {
    let (client, log) = recording_client(vec![
        ("PUT /drafts/r-draft-2", Ok(json(UPDATED))),
        ("PUT /drafts/18cmsg", Err((404, json(NOT_FOUND)))),
        (
            "pageToken=t2",
            Ok(listing(&[("r-draft-2", "18cmsg")], None)),
        ),
        (
            "GET /drafts?",
            Ok(listing(&[("r-other", "18cx")], Some("t2"))),
        ),
    ]);
    let p = GmailProvider::new(client);

    p.put_draft(
        &account(),
        &draft(),
        Some(&ProviderKey::new("18cmsg").unwrap()),
        &MessageMetadata::default(),
    )
    .await
    .unwrap();

    assert_eq!(urls(&log, "GET").len(), 2);
    assert!(
        urls(&log, "PUT")
            .last()
            .unwrap()
            .ends_with("/drafts/r-draft-2")
    );
}

#[tokio::test]
async fn removing_by_message_id_deletes_the_draft_that_holds_it() {
    let (client, log) = recording_client(vec![
        ("DELETE /drafts/r-draft-1", Ok(Value::Null)),
        ("DELETE /drafts/18cmsg", Err((404, json(NOT_FOUND)))),
        (
            "GET /drafts?",
            Ok(listing(&[("r-draft-1", "18cmsg")], None)),
        ),
    ]);
    let p = GmailProvider::new(client);

    p.delete_draft(&account(), &ProviderKey::new("18cmsg").unwrap())
        .await
        .unwrap();

    assert!(
        urls(&log, "DELETE")
            .last()
            .unwrap()
            .ends_with("/drafts/r-draft-1")
    );
}

#[tokio::test]
async fn removing_a_key_no_draft_holds_is_done_after_looking() {
    let (client, log) = recording_client(vec![
        ("DELETE /drafts/18cmsg", Err((404, json(NOT_FOUND)))),
        ("GET /drafts?", Ok(listing(&[], None))),
    ]);
    let p = GmailProvider::new(client);

    p.delete_draft(&account(), &ProviderKey::new("18cmsg").unwrap())
        .await
        .unwrap();

    assert_eq!(urls(&log, "GET").len(), 1);
}

#[tokio::test]
async fn a_listing_without_drafts_holds_nothing() {
    let (client, _log) = recording_client(vec![
        ("PUT /drafts/18cmsg", Err((404, json(NOT_FOUND)))),
        ("GET /drafts?", Ok(json!({}))),
    ]);
    let err = GmailProvider::new(client)
        .put_draft(
            &account(),
            &draft(),
            Some(&ProviderKey::new("18cmsg").unwrap()),
            &MessageMetadata::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.class(), FailureClass::Permanent);
}

#[tokio::test]
async fn a_400_on_update_is_resolved_like_a_404() {
    let (client, _log) = recording_client(vec![
        ("PUT /drafts/r-draft-1", Ok(json(UPDATED))),
        ("PUT /drafts/18cmsg", Err((400, json!({})))),
        (
            "GET /drafts?",
            Ok(listing(&[("r-draft-1", "18cmsg")], None)),
        ),
    ]);
    let key = GmailProvider::new(client)
        .put_draft(
            &account(),
            &draft(),
            Some(&ProviderKey::new("18cmsg").unwrap()),
            &MessageMetadata::default(),
        )
        .await
        .unwrap()
        .key;
    assert_eq!(key.as_str(), "r-draft-1");
}

#[tokio::test]
async fn a_400_on_update_stays_permanent_when_the_lookup_fails_transiently() {
    let (client, _log) = recording_client(vec![
        ("PUT /drafts/18cmsg", Err((400, json!({})))),
        ("GET /drafts?", Err((429, json!({})))),
    ]);
    let err = GmailProvider::new(client)
        .put_draft(
            &account(),
            &draft(),
            Some(&ProviderKey::new("18cmsg").unwrap()),
            &MessageMetadata::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.class(), FailureClass::Permanent);
}

#[tokio::test]
async fn the_lookup_asks_for_big_pages_and_only_the_ids() {
    let (client, log) = recording_client(vec![
        ("DELETE /drafts/18cmsg", Err((404, json(NOT_FOUND)))),
        ("GET /drafts?", Ok(listing(&[], Some("")))),
    ]);
    GmailProvider::new(client)
        .delete_draft(&account(), &ProviderKey::new("18cmsg").unwrap())
        .await
        .unwrap();
    let gets = urls(&log, "GET");
    assert_eq!(gets.len(), 1, "an empty page token ends the paging");
    assert!(gets[0].contains("maxResults=500"), "{gets:?}");
    assert!(
        gets[0].contains("fields=drafts(id,message/id),nextPageToken"),
        "{gets:?}"
    );
}
