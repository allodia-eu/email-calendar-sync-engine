//! Fetching a page's messages, one `messages.get` each, at the detail the host asked for.

use engine_core::mail::Message;
use engine_provider::MessageDetail;
use futures_util::{StreamExt, stream};

use crate::{
    error::GoogleError,
    fetch::{MAX_CONCURRENT_GETS, USERS_ME},
    normalize::{message_from_json, metadata_headers},
    transport::GoogleClient,
};

/// The response fields an `Identity` fetch keeps: everything it promises, and so no `snippet`,
/// which `format=metadata` returns whatever headers are asked for.
const IDENTITY_FIELDS: &str = "id,threadId,labelIds,sizeEstimate,internalDate,payload/headers";

/// Fetches one message (`format=metadata`, the headers `detail` needs) and normalizes it.
async fn get_message(
    client: &GoogleClient,
    id: &str,
    detail: MessageDetail,
) -> Result<Message, GoogleError> {
    use std::fmt::Write as _;
    let mut path = format!("{USERS_ME}/messages/{id}?format=metadata");
    for header in metadata_headers(detail) {
        let _ = write!(path, "&metadataHeaders={header}");
    }
    if detail == MessageDetail::Identity {
        path.push_str("&fields=");
        path.push_str(IDENTITY_FIELDS);
    }
    let doc = client.get(&client.url(&path)).await?;
    message_from_json(&doc)
}

/// What a page's fan-out fetched, and what stopped it early if anything did.
pub(crate) struct Fetched {
    /// Every message listed ahead of the failure, in list order.
    pub(crate) messages: Vec<Message>,
    /// The failure that ended the fan-out, typically Gmail's per-minute quota refusal.
    pub(crate) stopped: Option<GoogleError>,
}

/// Fetches every id full, up to [`MAX_CONCURRENT_GETS`] at a time, in the order `ids` gave.
///
/// A `404` is a message deleted in the race between the enumeration and its fetch: it drops
/// out of the result rather than failing the page, and a later delta reports the removal.
/// Ordered rather than completion-ordered so a page's rows land in the order the server
/// listed them however the individual fetches interleave.
///
/// Any other failure ends the fan-out and keeps what came before it, so the messages a page
/// fetched ahead of a refusal reach the store now rather than only once the page is fetched
/// again. They are paid for again then: Gmail's position in a listing is a page, not a message.
pub(crate) async fn get_messages(
    client: &GoogleClient,
    ids: Vec<String>,
    detail: MessageDetail,
) -> Fetched {
    let mut gets = stream::iter(ids)
        .map(|id| async move { get_message(client, &id, detail).await })
        .buffered(MAX_CONCURRENT_GETS);
    let mut messages = Vec::new();
    while let Some(result) = gets.next().await {
        match result {
            Ok(message) => messages.push(message),
            Err(GoogleError::Status { status: 404, .. }) => {}
            Err(err) => {
                return Fetched {
                    messages,
                    stopped: Some(err),
                };
            }
        }
    }
    Fetched {
        messages,
        stopped: None,
    }
}
