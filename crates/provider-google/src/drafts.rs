//! Storing a draft on the server, and removing one: Gmail's `users.drafts` collection.
//!
//! Gmail is the one transport here with a **draft object of its own**, so the key this
//! returns is a draft id, not a message id: `drafts.update` replaces a draft's content
//! and keeps that id, while the message underneath it is replaced and gets a new one.
//! Keying by the draft is what lets a re-save be one atomic call rather than a create
//! and a delete, which is what the other three adapters are reduced to.
//!
//! A caller may still hand back the id of a draft's message (an IMAP-style listing of Drafts
//! yields those): both verbs then resolve it to the draft that holds the message.
//!
//! A draft's keywords are labels on that message (`crate::named_labels`), put on after the
//! save by the message id the save answers with.

use engine_core::ids::ProviderKey;
use engine_provider::{Draft, ProviderResult};
use serde_json::{Value, json};
use time::OffsetDateTime;

use crate::{
    base64url,
    error::GoogleError,
    transport::{GoogleClient, encode_query_value},
    write_outcome::unread_answer,
};

/// The `users.drafts` collection.
const DRAFTS: &str = "/gmail/v1/users/me/drafts";

/// Stores `draft`, replacing the content of the draft named by `replacing` when there is
/// one, and returns the draft's id and the id of the message now under it, when the answer
/// carried one.
///
/// # Errors
///
/// A classified [`ProviderError`](engine_provider::ProviderError) on an assembly failure
/// or a rejected request, needing confirmation where the draft may have been stored.
pub(crate) async fn put_draft(
    client: &GoogleClient,
    draft: &Draft,
    replacing: Option<&ProviderKey>,
) -> ProviderResult<(ProviderKey, Option<String>)> {
    // The stored draft keeps its `Bcc` header, so resuming it restores every recipient;
    // it is stored in the mailbox and never delivered from here.
    let mime = engine_rfc5322::assemble_draft_message(draft, OffsetDateTime::now_utc())?;
    // Gmail's `raw` is URL-safe base64, unlike Graph's standard-base64 `sendMail`.
    let body = json!({ "message": { "raw": base64url::encode(&mime) } })
        .to_string()
        .into_bytes();

    let stored = match replacing {
        // One call: the draft keeps its id and the old content is gone when it returns,
        // so there is no window in which the account holds two.
        Some(existing) => update(client, existing, body).await?,
        None => client
            .post(&client.url(DRAFTS), "application/json", body)
            .await
            .map_err(GoogleError::into_write_error)?,
    };
    let message = stored
        .as_ref()
        .and_then(|s| s.pointer("/message/id"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    Ok((stored_key(stored.as_ref())?, message))
}

/// Replaces the draft `key` names. A key that is not a draft id, but the id of the message
/// under one (what a mailbox listing of Drafts yields), is answered `404` or `400`; it is
/// then resolved to its draft and the update repeated. A key no draft holds fails as first
/// answered, never as a create.
async fn update(
    client: &GoogleClient,
    key: &ProviderKey,
    body: Vec<u8>,
) -> ProviderResult<Option<Value>> {
    let put = |id: String| {
        let url = client.url(&format!("{DRAFTS}/{id}"));
        let body = body.clone();
        async move { client.put(&url, "application/json", body).await }
    };
    match put(key.as_str().to_owned()).await {
        Err(first) if is_not_a_draft(&first) => {
            // A 400 may be a genuine bad body: a list failure must not reclassify it.
            let resolved = match draft_of_message(client, key).await {
                Ok(found) => found,
                Err(_) if matches!(first, GoogleError::Status { status: 400, .. }) => {
                    return Err(first.into());
                }
                Err(list_error) => return Err(list_error.into()),
            };
            match resolved {
                Some(draft) => put(draft).await.map_err(GoogleError::into_write_error),
                None => Err(first.into()),
            }
        }
        other => other.map_err(GoogleError::into_write_error),
    }
}

/// Removes a stored draft, reporting one that is already gone as done.
///
/// A key that is a message id is resolved to its draft first (see [`update`]); it counts as
/// gone only when no draft holds that message.
///
/// # Errors
///
/// A classified [`ProviderError`](engine_provider::ProviderError) on any failure other
/// than the draft being absent.
pub(crate) async fn delete_draft(client: &GoogleClient, draft: &ProviderKey) -> ProviderResult<()> {
    let remove = |id: String| async move {
        client
            .delete(&client.url(&format!("{DRAFTS}/{id}")), None)
            .await
    };
    let outcome = match remove(draft.as_str().to_owned()).await {
        Err(first) if is_not_a_draft(&first) => match draft_of_message(client, draft).await? {
            Some(id) => remove(id).await,
            None => Ok(()),
        },
        other => other,
    };
    match outcome {
        Ok(()) => Ok(()),
        Err(gone) if gone.says_gone() => Ok(()),
        Err(other) => Err(other.into_write_error()),
    }
}

/// Whether `drafts.update` or `drafts.delete` refused the key as naming no draft.
fn is_not_a_draft(error: &GoogleError) -> bool {
    matches!(
        error,
        GoogleError::Status {
            status: 400 | 404,
            ..
        }
    )
}

/// The id of the draft whose message is `message`, found by paging `drafts.list`, which
/// carries each draft's message id. `None` when no draft holds it.
async fn draft_of_message(
    client: &GoogleClient,
    message: &ProviderKey,
) -> Result<Option<String>, GoogleError> {
    let mut url = client.url(&format!(
        "{DRAFTS}?maxResults=500&fields=drafts(id,message/id),nextPageToken"
    ));
    loop {
        let page = client.get(&url).await?;
        let held = page
            .get("drafts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|d| d.pointer("/message/id").and_then(Value::as_str) == Some(message.as_str()));
        if let Some(id) = held.and_then(|d| d.get("id")).and_then(Value::as_str) {
            return Ok(Some(id.to_owned()));
        }
        match page
            .get("nextPageToken")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
        {
            Some(token) => {
                url = client.url(&format!(
                    "{DRAFTS}?maxResults=500&fields=drafts(id,message/id),nextPageToken&pageToken={}",
                    encode_query_value(token)
                ));
            }
            None => return Ok(None),
        }
    }
}

/// The `id` of the stored draft, which is the draft's own id (see the module note). The status said
/// it was stored, so an answer that does not name it leaves the save unconfirmed.
fn stored_key(stored: Option<&Value>) -> ProviderResult<ProviderKey> {
    let id = stored
        .and_then(|s| s.get("id"))
        .and_then(Value::as_str)
        .ok_or_else(|| unread_answer("the draft's answer named no draft"))?;
    ProviderKey::new(id).map_err(|_| unread_answer("the draft's answer named an empty id"))
}

#[cfg(test)]
#[path = "drafts_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "drafts_resolve_tests.rs"]
mod resolve_tests;
