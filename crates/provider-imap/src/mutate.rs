//! Applying a [`MailEdit`] to its target message over an open IMAP connection.
//!
//! The free function [`edit_mail`] drives a `&mut Connection<S>` so it is generic
//! over the stream (the offline tests replay it over a mock) and the `Provider` impl
//! stays a thin lock-and-call. It maps the provider-neutral edits onto IMAP:
//! `SetKeywords` → `UID STORE ±FLAGS.SILENT`, `MoveTo` → `UID MOVE` (RFC 6851),
//! `Delete` → `UID STORE +FLAGS (\Deleted)` then `UID EXPUNGE` (UIDPLUS, RFC 4315).
//! A server without `UID EXPUNGE` has no command that removes one message and no other, so there
//! a `Delete` is refused before anything is sent: marking the message alone would leave it to be
//! destroyed by whichever client expunges the folder next, after the edit was reported as failed.
//! `SetMailboxes` and `SetCategories` are refused before anything is sent: a message is in one
//! folder, and its labels are keywords.
//! The target mailbox comes from the message key, not the provider's bound mailbox,
//! so one connected provider can edit a message in any of the account's folders.
//!
//! IMAP identity is `(mailbox, UIDVALIDITY, UID)`, so before any mutation the target
//! key's mailbox is `SELECT`ed and its returned `UIDVALIDITY` is checked against the
//! key's: a mismatch means the UID space was renumbered and every prior key is
//! stale, so the edit is a [`ProviderError::conflict`] (the caller re-syncs, then
//! retries) rather than a blind write against the wrong message. So is an edit of a message the
//! mailbox no longer holds, which the server would answer `OK` without doing anything.

use engine_provider::{MailEdit, MailEditReceipt, ProviderError, ProviderResult};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::{
    capability::Extension,
    error::{ImapError, ImapResult},
    mail::{keyword_to_flag, message_key},
    target::{reject_control_chars, select_message, select_target},
    transport::Connection,
};

/// Applies `edit` to its target message over `connection`, returning a receipt
/// carrying the edited message's key, and for a move the one the server's `COPYUID` gives it.
///
/// # Errors
///
/// - [`ProviderError::invalid_state`] if the target key is not a parseable IMAP key, or a mailbox
///   name (the key's source folder, or a move destination) contains a control character — IMAP
///   mailbox names cannot, and admitting `CR`/`LF`/`NUL` would let it inject a second command into
///   the protocol stream.
/// - [`ProviderError::conflict`] if the target mailbox's `UIDVALIDITY` has changed since the key
///   was synthesized, or the mailbox no longer holds the message (the key is stale; re-sync before
///   editing).
/// - One that needs confirming ([`ProviderError::requires_confirmation`]) where a command's answer
///   was lost, or a later command of the edit failed after an earlier one was carried out.
/// - A classified [`ProviderError`] from the underlying IMAP command otherwise.
pub(crate) async fn edit_mail<S>(
    connection: &mut Connection<S>,
    edit: &MailEdit,
) -> ProviderResult<MailEditReceipt>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let key = edit.target();
    if let MailEdit::SetMailboxes { .. } | MailEdit::SetCategories { .. } = edit {
        return Err(ProviderError::invalid_state(
            "IMAP files a message in one folder and keeps its labels as keywords",
        ));
    }
    if let MailEdit::MoveTo { destination, .. } = edit {
        reject_control_chars(destination.as_str())?;
    }
    // Resolve + SELECT the key's own mailbox (a move's source, a delete's home,
    // read-write since this mutates) and guard `UIDVALIDITY`: shared with the read
    // path so the stale-key and CR/LF-injection guards cannot drift apart.
    let (_mailbox, uid, _selected) = match edit {
        // Nothing to change, so nothing to be missing.
        MailEdit::SetKeywords { add, remove, .. } if add.is_empty() && remove.is_empty() => {
            select_target(connection, key).await?
        }
        _ => select_message(connection, key).await?,
    };

    let set = uid.to_string();
    let mut moved_key = None;
    match edit {
        MailEdit::SetKeywords { add, remove, .. } => {
            if !add.is_empty() {
                connection
                    .uid_store(&set, &flags_item('+', add.iter()))
                    .await?;
            }
            if !remove.is_empty() {
                let removed = connection
                    .uid_store(&set, &flags_item('-', remove.iter()))
                    .await;
                removed.map_err(|err| after(!add.is_empty(), err))?;
            }
            // Both sides empty is a no-op (no STORE issued); the receipt still
            // resolves the pending op.
        }
        MailEdit::SetMailboxes { .. } | MailEdit::SetCategories { .. } => {}
        MailEdit::MoveTo { destination, .. } => {
            let destination = destination.as_str();
            let moved = connection.uid_move_one(uid, destination).await?;
            moved_key = moved.map(|(validity, uid)| message_key(destination, validity, uid));
        }
        MailEdit::Delete { .. } => {
            delete_uids(connection, &set).await?;
        }
    }

    Ok(MailEditReceipt::new(key.clone()).with_moved_key(moved_key))
}

/// Deletes the messages `set` names in the open mailbox: `\Deleted`, then `UID EXPUNGE`.
///
/// # Errors
///
/// [`ProviderError::invalid_state`], with nothing sent, on a server that has no `UID EXPUNGE`;
/// a classified [`ProviderError`] otherwise. Once they are marked, any failure needs confirming: a
/// second attempt would mark a message somebody has undeleted since, and destroy it.
pub(crate) async fn delete_uids<S>(connection: &mut Connection<S>, set: &str) -> ProviderResult<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    if !connection.negotiated.has(Extension::UidPlus) {
        return Err(ProviderError::invalid_state(
            "this server cannot delete one message for good: it has no UID EXPUNGE",
        ));
    }
    mark_deleted(connection, set).await?;
    let expunged = connection.uid_expunge(set).await;
    expunged.map_err(|err| after(true, err))
}

/// Marks the messages `set` names in the open mailbox `\Deleted`, leaving them there.
pub(crate) async fn mark_deleted<S>(connection: &mut Connection<S>, set: &str) -> ImapResult<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    connection.uid_store(set, "+FLAGS.SILENT (\\Deleted)").await
}

/// `err` as the outcome of an edit whose earlier command was carried out where `changed`: the edit
/// is part made, and starting it again would undo what others did meanwhile.
pub(crate) fn after(changed: bool, err: ImapError) -> ProviderError {
    let err = ProviderError::from(err);
    if changed {
        err.after_a_step_was_made()
    } else {
        err
    }
}

/// Builds a `±FLAGS.SILENT (<flags>)` STORE item from a set of keywords, with `sign`
/// `'+'` (add) or `'-'` (remove). `.SILENT` suppresses the FETCH echo. Caller
/// guarantees the iterator is non-empty.
fn flags_item<'a>(
    sign: char,
    keywords: impl Iterator<Item = &'a engine_core::mail::Keyword>,
) -> String {
    let flags = keywords.map(keyword_to_flag).collect::<Vec<_>>().join(" ");
    format!("{sign}FLAGS.SILENT ({flags})")
}

#[cfg(test)]
#[path = "mutate_tests.rs"]
mod tests;
