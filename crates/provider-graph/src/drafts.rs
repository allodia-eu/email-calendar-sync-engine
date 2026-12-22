//! Storing a draft on the server, and removing one: `POST /me/messages` in MIME format,
//! and `POST /me/messages/{id}/permanentDelete`.
//!
//! Graph creates a draft from the same base64 MIME the send path hands `/sendMail`, so
//! one assembler serves both and a saved draft is byte-identical to what sending it
//! would have delivered.
//!
//! **A re-save rewrites the stored message in place** ([`crate::drafts_patch`]): the key
//! and the `internetMessageId` are unchanged, and the draft stays where it is in the
//! folder rather than jumping on every save. An attachment change is part of that:
//! attachments are resources of their own, so only the ones that changed are sent
//! ([`crate::drafts_attachments`]) and the message still keeps its id.
//!
//! The fallback creates the new message and purges the old, and is reached in two cases
//! only: a draft carrying an iTIP part, which no message-resource property expresses,
//! and a draft that has been deleted from another device, where there is nothing to
//! rewrite and nothing to purge. Then the key **moves**, which is why the caller keeps
//! whatever key comes back rather than assuming.
//!
//! What the stored message answers with carries its categories, which is where its keywords are
//! kept (`crate::categories`), so the caller can set them without reading the message again.

use engine_core::ids::ProviderKey;
use engine_provider::{Draft, ProviderResult};
use time::OffsetDateTime;

use crate::{error::GraphError, transport::GraphClient, write_outcome::unread_answer};

/// Stores `draft` in the account's Drafts folder and returns its key (the key `replacing`
/// named when the stored message could be rewritten in place, else the new message's id) and
/// the categories the stored message carries, when the answer said.
///
/// # Errors
///
/// A classified [`ProviderError`](engine_provider::ProviderError) if the store failed, needing
/// confirmation where the draft may have been stored. A failure to remove a superseded message is
/// **not** one: the new draft is stored, and reporting it would have the caller create a further
/// copy on retry.
pub(crate) async fn put_draft(
    client: &GraphClient,
    draft: &Draft,
    replacing: Option<&ProviderKey>,
) -> ProviderResult<(ProviderKey, Option<Vec<String>>)> {
    if let Some(existing) = replacing
        && let Some(patched) = crate::drafts_patch::patch_in_place(client, draft, existing).await?
    {
        return Ok(patched);
    }

    // The stored draft keeps its `Bcc` header, so resuming it restores every recipient;
    // it is created in the mailbox and never delivered from here.
    let mime = engine_rfc5322::assemble_draft_message(draft, OffsetDateTime::now_utc())?;
    let body = engine_rfc5322::base64_encode(&mime).into_bytes();
    // MIME format, exactly as `sendMail` takes it: `text/plain` is the **request's**
    // content type, declaring that the body is a base64 RFC 5322 message, and says
    // nothing about the message's own parts. An HTML draft is a `multipart/alternative`
    // inside that MIME, and Graph parses it and stores the draft as `body.contentType:
    // html` (live-verified).
    let created = client
        .post(&client.url("/messages"), "text/plain", body)
        .await
        .map_err(GraphError::into_write_error)?;

    let key = created_key(created.as_ref())?;
    if let Some(superseded) = replacing {
        // Best effort by design (see the module note).
        let _ = remove(client, superseded).await;
    }
    Ok((key, crate::categories::held_categories(created.as_ref())))
}

/// Removes a stored draft, reporting one that is already gone as done.
///
/// # Errors
///
/// A classified [`ProviderError`](engine_provider::ProviderError) on any failure other
/// than the message being absent.
pub(crate) async fn delete_draft(client: &GraphClient, draft: &ProviderKey) -> ProviderResult<()> {
    remove(client, draft).await
}

/// `POST /me/messages/{id}/permanentDelete`, treating a message that is not there as
/// the state the caller asked for.
///
/// **A hard delete, matching what the other three adapters do.** `DELETE
/// /me/messages/{id}` would only move the message to Deleted Items, so a discarded
/// draft would stay recoverable on Graph and be gone everywhere else, and a host would
/// have to know which provider it was talking to in order to say what it had done.
///
/// **Graph says "gone" two different ways, and which one depends on the endpoint**
/// (both observed against a real mailbox). Retrying this call on a draft the previous
/// attempt purged answers `404 ErrorItemNotFound`, which is the shape this verb meets
/// in practice. The soft `DELETE /me/messages/{id}` answers `403
/// ErrorCannotDeleteObject` for a message it has already moved, and so does the purge path
/// during the retention window. Either means the draft is not there, which is what was asked.
/// The code is matched rather than the bare status, since a genuine permission failure is also
/// a `403` and must still surface.
///
/// The `403` is taken for done on a draft alone. The code reads "cannot delete", which a message
/// that is still there can answer too, so deleting any other message for good
/// ([`crate::mutate`]) reports it.
async fn remove(client: &GraphClient, draft: &ProviderKey) -> ProviderResult<()> {
    let sent = client
        .post(
            &client.url(&format!("/messages/{}/permanentDelete", draft.as_str())),
            "application/json",
            Vec::new(),
        )
        .await;
    if sent.as_ref().is_err_and(already_gone) {
        return Ok(());
    }
    GraphError::optional_answer(sent).map(|_| ())
}

/// Whether a failed permanent delete means the draft is not there.
fn already_gone(err: &GraphError) -> bool {
    err.says_item_gone()
        || matches!(err, GraphError::Status { status: 403, code: Some(code), .. }
            if code == "ErrorCannotDeleteObject")
}

/// The `id` Graph assigned the created message. The status said it was stored, so an answer that
/// does not name it leaves the save unconfirmed.
fn created_key(created: Option<&serde_json::Value>) -> ProviderResult<ProviderKey> {
    let id = created
        .and_then(|c| c.get("id"))
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| unread_answer("the draft's answer named no message"))?;
    ProviderKey::new(id).map_err(|_| unread_answer("the draft's answer named an empty id"))
}

#[cfg(test)]
#[path = "drafts_tests.rs"]
mod tests;
