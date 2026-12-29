//! Applying a [`MailEdit`] to a Gmail message via `messages.modify`/`trash`/`delete`.
//!
//! Gmail's mutation surface is **label deltas** (`addLabelIds`/`removeLabelIds`), so the
//! neutral edits map as:
//!
//! - [`MailEdit::SetKeywords`] → a label delta, with the keyword axis translated to Gmail's state
//!   labels: `$seen` is the **absence** of `UNREAD` (so setting `$seen` *removes* `UNREAD`, and
//!   clearing it *adds* `UNREAD` — an inversion), and `$flagged` is `STARRED`. Keywords Gmail has
//!   no label for are skipped.
//! - [`MailEdit::SetMailboxes`] → the label delta itself: the message is filed in and taken out of
//!   exactly those labels and stays wherever else it is. How a label is applied and removed.
//! - [`MailEdit::SetCategories`] is refused: Gmail has no categories.
//! - [`MailEdit::MoveTo`] naming its source → Gmail's own move: that label off (and `INBOX` when
//!   archiving), the destination on, every other label kept.
//! - [`MailEdit::MoveTo`] without one → the neutral "ends up in exactly the destination" contract
//!   (matching JMAP's `mailboxIds` replacement). Because Gmail is multi-membership and `modify`
//!   takes deltas, the current place labels are fetched and all of them (bar the destination, the
//!   keyword-state labels, the unfiled labels such as an inbox category, and the system labels
//!   `modify` cannot touch) are removed while the destination is added. A move to `TRASH` uses the
//!   dedicated `messages.trash` (the idiomatic, single-call trash), and a move to the synthetic
//!   archive id is the **archive** — Gmail has no Archive label, so it removes the place labels and
//!   adds none.
//! - [`MailEdit::Delete`] → `messages.delete`, a **permanent** delete past Trash, which the full
//!   `mail.google.com` scope enables.

use std::collections::BTreeSet;

use engine_core::{
    ids::{MailboxId, ProviderKey},
    mail::{Keyword, SystemKeyword},
};
use engine_provider::{MailEdit, MailEditReceipt, ProviderError, ProviderResult};

use crate::{
    error::GoogleError,
    fetch,
    named_labels::NamedLabels,
    normalize::{ALL_MAIL_ID, is_unfiled_label},
    transport::GoogleClient,
};

/// The Gmail system label id for the Trash place — a `MoveTo` here uses `messages.trash`.
const TRASH_LABEL: &str = "TRASH";

/// The Gmail system label id for the Inbox, which archiving takes off.
const INBOX_LABEL: &str = "INBOX";

/// System labels `messages.modify` refuses to add/remove (they are system-managed), plus
/// the keyword-state labels a *move* must preserve (read/flag state, not a place). Kept
/// out of a `MoveTo` replacement's remove set so the modify is not rejected and the
/// message's state survives the move.
const UNTOUCHABLE_ON_MOVE: &[&str] = &["SENT", "DRAFT", "CHAT", "UNREAD", "STARRED"];

/// Applies `edit` to its target message, returning the receipt the outbox records.
///
/// # Errors
///
/// A classified [`ProviderError`](engine_provider::ProviderError): a stale target is a
/// [`Conflict`](engine_core::error::FailureClass::Conflict); auth and rate limit map from the
/// HTTP status; one that needs confirming where the edit may have been made
/// ([`GoogleError::into_write_error`]).
pub(crate) async fn edit(
    client: &GoogleClient,
    edit: &MailEdit,
    named: &NamedLabels,
) -> ProviderResult<MailEditReceipt> {
    let key = edit.target();
    match edit {
        MailEdit::SetKeywords { add, remove, .. } => {
            let (add_labels, remove_labels) = keyword_label_delta(add, remove)?;
            modify(client, key, &add_labels, &remove_labels).await?;
        }
        MailEdit::SetMailboxes { add, remove, .. } => {
            modify(client, key, &label_ids(add), &label_ids(remove)).await?;
        }
        MailEdit::SetCategories { .. } => {
            return Err(ProviderError::invalid_state(
                "Gmail has no categories; a label is a mailbox the message is filed in",
            ));
        }
        MailEdit::MoveTo {
            destination,
            source: Some(source),
            ..
        } => move_out_of(client, key, source, destination).await?,
        MailEdit::MoveTo { destination, .. } => move_to(client, key, destination, named).await?,
        MailEdit::Delete { .. } => {
            // Permanent delete (past Trash), enabled by the full mail.google.com scope.
            // A message that is gone is deleted.
            match client.delete(&client.url(&messages_path(key)), None).await {
                Ok(()) => {}
                Err(gone) if gone.says_gone() => {}
                Err(other) => return Err(other.into_write_error()),
            }
        }
    }
    // A message's `id` is "the immutable ID of the message" (the `users.messages` reference).
    let moved_key = matches!(edit, MailEdit::MoveTo { .. }).then(|| key.clone());
    Ok(MailEditReceipt::new(key.clone()).with_moved_key(moved_key))
}

/// Moves `key` to `destination`: `messages.trash` for the Trash label, otherwise a
/// replacement `modify` that leaves the message in exactly the destination (bar
/// preserved state/system labels, and the labels standing for a keyword: those are state
/// too, not a place).
///
/// A move to the synthetic archive id is the **archive**, and is the one destination
/// that is added to *nothing*: [`ALL_MAIL_ID`] is an id this adapter reserves for the
/// mailbox it synthesizes ([`crate::normalize::all_mail_mailbox`]) because Gmail exposes
/// no label for the archive — an archived message simply carries no place label. Sending it
/// back as a label would be a `400 invalidArgument` on a name Gmail has never heard of,
/// so archiving is the removals alone.
async fn move_to(
    client: &GoogleClient,
    key: &ProviderKey,
    destination: &MailboxId,
    named: &NamedLabels,
) -> ProviderResult<()> {
    if destination.as_str() == TRASH_LABEL {
        return trash(client, key).await;
    }
    let label = destination.as_str();
    let current = fetch::message_labels(client, key).await?;
    let remove: Vec<String> = current
        .into_iter()
        .filter(|current| {
            current != label
                && !UNTOUCHABLE_ON_MOVE.contains(&current.as_str())
                && !is_unfiled_label(current)
                && !named.contains(current)
        })
        .collect();
    let remove_refs: Vec<&str> = remove.iter().map(String::as_str).collect();
    let add: &[&str] = if label == ALL_MAIL_ID {
        &[]
    } else {
        std::slice::from_ref(&label)
    };
    modify(client, key, add, &remove_refs).await
}

/// Moves `key` out of `source` into `destination`, as Gmail's own move does: the source label
/// comes off (and `INBOX` too when the destination is the archive), the destination goes on,
/// and every other label stays. No read first: the delta names what changes. A move to `TRASH`
/// is `messages.trash`, which keeps the labels as well.
async fn move_out_of(
    client: &GoogleClient,
    key: &ProviderKey,
    source: &MailboxId,
    destination: &MailboxId,
) -> ProviderResult<()> {
    if destination.as_str() == TRASH_LABEL {
        return trash(client, key).await;
    }
    let archive = destination.as_str() == ALL_MAIL_ID;
    let mut remove: Vec<&str> = Vec::new();
    let source = source.as_str();
    if source != destination.as_str()
        && source != ALL_MAIL_ID
        && !UNTOUCHABLE_ON_MOVE.contains(&source)
    {
        remove.push(source);
    }
    if archive && source != INBOX_LABEL {
        remove.push(INBOX_LABEL);
    }
    let add: Vec<&str> = if archive {
        Vec::new()
    } else {
        vec![destination.as_str()]
    };
    modify(client, key, &add, &remove).await
}

/// `POST`s `messages.trash`: the message goes to Trash and keeps its labels.
async fn trash(client: &GoogleClient, key: &ProviderKey) -> ProviderResult<()> {
    let sent = client
        .post(
            &client.url(&format!("{}/trash", messages_path(key))),
            "application/json",
            b"{}".to_vec(),
        )
        .await;
    GoogleError::optional_answer(sent).map(|_| ())
}

/// `POST`s `messages.modify` with the given label deltas (a no-op when both are empty).
async fn modify(
    client: &GoogleClient,
    key: &ProviderKey,
    add: &[&str],
    remove: &[&str],
) -> ProviderResult<()> {
    let body = serde_json::json!({
        "addLabelIds": add,
        "removeLabelIds": remove,
    });
    let body = serde_json::to_vec(&body).map_err(GoogleError::from)?;
    let sent = client
        .post(
            &client.url(&format!("{}/modify", messages_path(key))),
            "application/json",
            body,
        )
        .await;
    GoogleError::optional_answer(sent).map(|_| ())
}

/// The label deltas for a keyword change, translating the keyword axis to Gmail's state
/// labels — `$seen` inverts against `UNREAD`, `$flagged` is `STARRED`. Any other keyword
/// is an error rather than a skip: Gmail has no label for it, so writing it would change
/// nothing while answering success.
fn keyword_label_delta(
    add: &BTreeSet<Keyword>,
    remove: &BTreeSet<Keyword>,
) -> ProviderResult<(Vec<&'static str>, Vec<&'static str>)> {
    let mut add_labels = Vec::new();
    let mut remove_labels = Vec::new();
    for keyword in add {
        match keyword.as_system() {
            // Marking read = removing UNREAD.
            Some(SystemKeyword::Seen) => remove_labels.push("UNREAD"),
            Some(SystemKeyword::Flagged) => add_labels.push("STARRED"),
            other => return Err(unwritable(keyword, other)),
        }
    }
    for keyword in remove {
        match keyword.as_system() {
            // Marking unread = adding UNREAD.
            Some(SystemKeyword::Seen) => add_labels.push("UNREAD"),
            Some(SystemKeyword::Flagged) => remove_labels.push("STARRED"),
            other => return Err(unwritable(keyword, other)),
        }
    }
    Ok((add_labels, remove_labels))
}

/// Rejects a keyword Gmail has no label for, rather than dropping it.
///
/// Gmail's writable keyword-ish state is `UNREAD` and `STARRED` and nothing else, so
/// anything else applied here would be a no-op the caller reads as done — the silent
/// success this codebase keeps guarding against, and the reason a junk report is its own
/// verb (`crate::report`) instead of a `$junk` keyword write.
fn unwritable(keyword: &Keyword, system: Option<SystemKeyword>) -> ProviderError {
    let hint = match system {
        Some(SystemKeyword::Junk | SystemKeyword::NotJunk | SystemKeyword::Phishing) => {
            "; report it through Provider::report_message instead"
        }
        _ => "",
    };
    ProviderError::invalid_state(format!(
        "Gmail can write only the $seen and $flagged keywords; got {}{hint}",
        keyword.as_str()
    ))
}

/// The label ids of `mailboxes`, as `messages.modify` takes them.
fn label_ids(mailboxes: &BTreeSet<MailboxId>) -> Vec<&str> {
    mailboxes.iter().map(MailboxId::as_str).collect()
}

/// The message resource path for `key` (`/gmail/v1/users/me/messages/{id}`).
fn messages_path(key: &ProviderKey) -> String {
    format!("/gmail/v1/users/me/messages/{}", key.as_str())
}

#[cfg(test)]
#[path = "mutate_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "mutate_removal_tests.rs"]
mod removal_tests;
