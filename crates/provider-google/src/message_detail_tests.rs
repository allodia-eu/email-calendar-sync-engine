//! `MessageDetail` on the listing: the headers each `messages.get` asks for, and that the
//! promised fields are still filled.

use engine_core::sync::SyncState;
use engine_provider::MessageDetail;

use crate::{
    fetch::{delta_page, listed_page},
    named_labels::NamedLabels,
    normalize::METADATA_HEADERS,
    test_support::{json, recording_client},
    window_listing::Listing,
};

const LIST: &str = include_str!("../tests/fixtures/mail/messages_list.json");
const META: &str = include_str!("../tests/fixtures/mail/message_metadata.json");

fn whole() -> Listing {
    Listing {
        label: None,
        after: None,
        before: None,
    }
}

/// The `metadataHeaders` of every `messages.get` in `log`, per request.
fn headers_asked(log: &[crate::test_support::Request]) -> Vec<Vec<String>> {
    log.iter()
        .filter(|request| request.url.contains("/messages/message-"))
        .map(|request| {
            assert!(request.url.contains("format=metadata"), "{}", request.url);
            request
                .url
                .split(['?', '&'])
                .filter_map(|pair| pair.strip_prefix("metadataHeaders="))
                .map(str::to_owned)
                .collect()
        })
        .collect()
}

fn routes() -> Vec<(&'static str, crate::test_support::FakeRoute)> {
    vec![
        ("/messages?maxResults", Ok(json(LIST))),
        ("/messages/message-", Ok(json(META))),
    ]
}

#[tokio::test]
async fn identity_asks_for_the_message_id_header_only() {
    let (client, log) = recording_client(routes());
    let page = listed_page(
        &client,
        None,
        &whole(),
        &NamedLabels::default(),
        MessageDetail::Identity,
    )
    .await
    .unwrap();
    assert_eq!(page.messages.len(), 3);
    let asked = headers_asked(&log.lock().unwrap());
    assert_eq!(asked.len(), 3);
    for headers in asked {
        assert_eq!(headers, ["Message-Id"]);
    }
    let fields = "fields=id,threadId,labelIds,sizeEstimate,internalDate,payload/headers";
    let gets = log.lock().unwrap();
    let gets = gets.iter().filter(|r| r.url.contains("/messages/message-"));
    assert!(gets.clone().all(|r| r.url.ends_with(fields)), "{gets:?}");
    for message in &page.messages {
        assert!(message.received_at.is_some());
        assert!(message.size.is_some());
        assert_eq!(message.envelope.message_id.len(), 1);
    }
}

#[tokio::test]
async fn full_asks_for_the_whole_header_set() {
    let (client, log) = recording_client(routes());
    listed_page(
        &client,
        None,
        &whole(),
        &NamedLabels::default(),
        MessageDetail::Full,
    )
    .await
    .unwrap();
    for headers in headers_asked(&log.lock().unwrap()) {
        assert_eq!(headers, METADATA_HEADERS);
    }
    assert!(
        log.lock()
            .unwrap()
            .iter()
            .all(|r| !r.url.contains("fields="))
    );
}

/// A delta page fails whole and its cursor stays where it was, so a message that failed one would
/// stop the account's sync at the same place every time.
#[tokio::test]
async fn a_message_with_an_unreadable_date_does_not_stop_the_delta() {
    let history = serde_json::json!({
        "history": [{ "messagesAdded": [{ "message": { "id": "message-1" } }] }],
        "historyId": "99"
    });
    let mut message = json(META);
    message["internalDate"] = serde_json::json!("not-a-number");
    let (client, _) = recording_client(vec![
        ("/history?", Ok(history)),
        ("/messages/message-", Ok(message)),
    ]);
    let page = delta_page(
        &client,
        &SyncState::new("1"),
        None,
        &NamedLabels::default(),
        MessageDetail::Full,
    )
    .await
    .unwrap();
    assert_eq!(page.changed.len(), 1);
    assert_eq!(page.next_cursor, SyncState::new("99"));
}

#[tokio::test]
async fn a_delta_refetch_honours_the_detail() {
    let history = serde_json::json!({
        "history": [{ "messagesAdded": [{ "message": { "id": "message-1" } }] }],
        "historyId": "99"
    });
    let (client, log) = recording_client(vec![
        ("/history?", Ok(history)),
        ("/messages/message-", Ok(json(META))),
    ]);
    let page = delta_page(
        &client,
        &SyncState::new("1"),
        None,
        &NamedLabels::default(),
        MessageDetail::Identity,
    )
    .await
    .unwrap();
    assert_eq!(page.changed.len(), 1);
    assert_eq!(headers_asked(&log.lock().unwrap()), [["Message-Id"]]);
}
