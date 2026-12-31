//! Applying a [`MailEdit`] to an already-synced Graph message.
//!
//! Graph models mail state as typed properties, not a keyword set (`graph.md`), so the
//! three provider-neutral edits (`modeling.md`) map onto three *different* Graph shapes:
//!
//! - [`MailEdit::SetKeywords`] → `PATCH /messages/{id}` toggling `isRead` (`$seen`) and
//!   `flag.flagStatus` (`$flagged`), and `categories` for a keyword the host gave a name
//!   (`crate::categories`), which is also how a sent copy's keywords are kept. Any other keyword is
//!   **rejected**, never silently dropped: `$draft` is read-only, and Graph keeps no free-form
//!   keyword.
//! - [`MailEdit::SetCategories`] → the message's `categories` read and written back with those
//!   names changed (`crate::categories_set`), under the read's `If-Match`.
//! - [`MailEdit::SetMailboxes`] is refused: a Graph message is in one folder.
//! - [`MailEdit::MoveTo`] → `POST /messages/{id}/move { destinationId }`. Immutable ids are stable
//!   across a move (live-verified — the moved copy keeps its id), so the receipt key is the
//!   unchanged target and the next sync of the destination folder reconciles the new membership,
//!   exactly like JMAP.
//! - [`MailEdit::Delete`] → `POST /messages/{id}/permanentDelete` — a hard delete, the neutral
//!   irreversible-delete contract (a Trash move is `MoveTo(trash)`, not this). A message that is
//!   not there (`404 ErrorItemNotFound`) is deleted. `403 ErrorCannotDeleteObject` is a failure: a
//!   message purged before answers it, and so may one that is still there and may not be deleted.
//!
//! Mail edits carry no ETag guard (the [`MailEdit`] shape has none), so, like IMAP `UID STORE`
//! and JMAP `Email/set`, every other write is unconditional (no `If-Match`).

use std::collections::BTreeSet;

use engine_core::{
    ids::{MailboxId, ProviderKey},
    mail::{Keyword, SystemKeyword},
};
use engine_provider::{MailEdit, MailEditReceipt, ProviderError, ProviderResult};
use serde_json::{Map, Value, json};

use crate::{categories::Categories, error::GraphError, transport::GraphClient};

/// Applies `edit` to its target message, returning a receipt carrying the (immutable,
/// so unchanged) target key.
///
/// # Errors
///
/// A classified [`ProviderError`]: [`InvalidState`] for a keyword Graph cannot express;
/// otherwise the underlying write's status classification (a `429`→rate limit, other
/// 4xx→permanent), or one that needs confirming where the edit may have been made
/// ([`GraphError::into_write_error`]).
///
/// [`InvalidState`]: engine_core::error::FailureClass::InvalidState
pub(crate) async fn edit_mail(
    client: &GraphClient,
    categories: &Categories,
    edit: &MailEdit,
) -> ProviderResult<MailEditReceipt> {
    let target = edit.target();
    match edit {
        MailEdit::SetKeywords { add, remove, .. } => {
            set_keywords(client, categories, target, add, remove).await
        }
        MailEdit::SetCategories { add, remove, .. } => {
            crate::categories_set::set_categories(client, target, add, remove).await
        }
        MailEdit::SetMailboxes { .. } => Err(ProviderError::invalid_state(
            "a Graph message is in one folder; its labels are categories",
        )),
        MailEdit::MoveTo { destination, .. } => move_to(client, target, destination).await,
        MailEdit::Delete { .. } => delete(client, target).await,
    }
}

/// `PATCH /messages/{id}` toggling `isRead`/`flag` from the neutral keyword sets, and the
/// message's categories for a named keyword. An empty patch (both sides empty) is a no-op: no
/// request, and the receipt resolves the pending op.
async fn set_keywords(
    client: &GraphClient,
    categories: &Categories,
    target: &ProviderKey,
    add: &BTreeSet<Keyword>,
    remove: &BTreeSet<Keyword>,
) -> ProviderResult<MailEditReceipt> {
    let named = |set: &BTreeSet<Keyword>| -> Vec<_> {
        set.iter()
            .filter_map(|keyword| categories.named(keyword))
            .collect()
    };
    let (named_add, named_remove) = (named(add), named(remove));
    let unnamed = |set: &BTreeSet<Keyword>| -> BTreeSet<Keyword> {
        set.iter()
            .filter(|keyword| categories.named(keyword).is_none())
            .cloned()
            .collect()
    };
    let body = keyword_patch(&unnamed(add), &unnamed(remove))?;
    if !named_add.is_empty() || !named_remove.is_empty() {
        let key = categories
            .apply(client, target, &named_add, &named_remove, body)
            .await?;
        return Ok(MailEditReceipt::new(key));
    }
    if body.is_empty() {
        return Ok(MailEditReceipt::new(target.clone()));
    }
    let sent = client
        .patch(
            &client.url(&format!("/messages/{}", target.as_str())),
            "application/json",
            None,
            serde_json::to_vec(&Value::Object(body)).map_err(GraphError::from)?,
        )
        .await;
    GraphError::optional_answer(sent)?;
    Ok(MailEditReceipt::new(target.clone()))
}

/// Builds the `PATCH /messages/{id}` body from the add/remove keyword sets, mapping `$seen`
/// to `isRead` and `$flagged` to `flag.flagStatus` and rejecting any keyword Graph has no
/// property for (never a partial, false-success write).
fn keyword_patch(
    add: &BTreeSet<Keyword>,
    remove: &BTreeSet<Keyword>,
) -> ProviderResult<Map<String, Value>> {
    let mut body = Map::new();
    for keyword in add {
        apply_keyword(&mut body, keyword, true)?;
    }
    for keyword in remove {
        apply_keyword(&mut body, keyword, false)?;
    }
    Ok(body)
}

/// Sets (`set`) or clears the one Graph property a system keyword maps to. `$seen`→`isRead`
/// bool; `$flagged`→`flag.flagStatus` (`flagged`/`notFlagged`). Any other keyword without a
/// registered name is rejected: Graph exposes no writable property for it (`$draft` is
/// read-only), so applying it would be a silent no-op the caller reads as done.
fn apply_keyword(
    body: &mut Map<String, Value>,
    keyword: &Keyword,
    set: bool,
) -> ProviderResult<()> {
    match keyword.as_system() {
        Some(SystemKeyword::Seen) => {
            body.insert("isRead".to_owned(), json!(set));
        }
        Some(SystemKeyword::Flagged) => {
            let status = if set { "flagged" } else { "notFlagged" };
            body.insert("flag".to_owned(), json!({ "flagStatus": status }));
        }
        _ => {
            return Err(ProviderError::invalid_state(format!(
                "Graph mail can write only the $seen and $flagged keywords; got {}",
                keyword.as_str()
            )));
        }
    }
    Ok(())
}

/// `POST /messages/{id}/move { destinationId }`. Immutable ids survive a move, so the
/// receipt carries the unchanged target key and the destination folder reconciles the new
/// membership on its next sync (the JMAP shape, not IMAP's new-key-on-move). The moved key is the
/// `id` of the message the answer carries: a move to an archive mailbox changes even an immutable
/// id (`outlook-immutable-id`, "Lifetime of immutable IDs").
async fn move_to(
    client: &GraphClient,
    target: &ProviderKey,
    destination: &MailboxId,
) -> ProviderResult<MailEditReceipt> {
    let body = json!({ "destinationId": destination.as_str() });
    let sent = client
        .post(
            &client.url(&format!("/messages/{}/move", target.as_str())),
            "application/json",
            serde_json::to_vec(&body).map_err(GraphError::from)?,
        )
        .await;
    let answer = GraphError::optional_answer(sent)?;
    let moved_key = answer
        .as_ref()
        .and_then(|message| message["id"].as_str())
        .and_then(|id| ProviderKey::new(id).ok());
    Ok(MailEditReceipt::new(target.clone()).with_moved_key(moved_key))
}

/// `POST /messages/{id}/permanentDelete`, an irreversible hard delete. A message that is not there
/// is deleted ([`GraphError::says_item_gone`]).
async fn delete(client: &GraphClient, target: &ProviderKey) -> ProviderResult<MailEditReceipt> {
    let sent = client
        .post(
            &client.url(&format!("/messages/{}/permanentDelete", target.as_str())),
            "application/json",
            Vec::new(),
        )
        .await;
    if !sent.as_ref().is_err_and(GraphError::says_item_gone) {
        GraphError::optional_answer(sent)?;
    }
    Ok(MailEditReceipt::new(target.clone()))
}

#[cfg(test)]
#[path = "mutate_tests.rs"]
mod tests;
