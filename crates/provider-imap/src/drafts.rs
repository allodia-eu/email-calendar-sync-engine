//! Storing a draft on the server, and removing one.
//!
//! `APPEND`s the assembled message to the account's `\Drafts` folder, then removes the
//! copy it supersedes (`UID STORE +FLAGS (\Deleted)` + `UID EXPUNGE`, RFC 4315). Both
//! halves are stream-generic and live here rather than on the provider, so the ordering
//! rule below is unit-testable against a mock stream.
//!
//! **The append comes first, and the removal may fail without failing the save.** IMAP
//! messages are immutable, so "replace" is two commands with no transaction around
//! them, and the order decides which way a partial failure falls: append-then-remove
//! leaves the user two drafts, remove-then-append can leave them none. For a message
//! nobody has sent, a duplicate is recoverable and a loss is not. A removal that fails
//! therefore returns the new key rather than an error: the save itself was made.
//!
//! **The copy to remove is found before the append.** A key minted without UIDPLUS names it by
//! `Message-ID`, and a host may keep one `Message-ID` across the saves of a draft, so a search
//! afterwards finds the new copy too. On a server with no `UID EXPUNGE` the superseded copy is
//! marked `\Deleted` and stays: whoever expunges the folder next removes what was replaced.
//!
//! **A draft's keywords ride its `APPEND`**, like a Sent copy's, those the Drafts folder keeps
//! ([`crate::store_message`]). Every save appends a new message,
//! so each one carries exactly the keywords that save asked for.

use engine_core::{
    ids::{MessageIdHeader, ProviderKey},
    mail::MessageMetadata,
};
use engine_provider::{Draft, DraftReceipt, ProviderResult};
use engine_rfc5322::assemble_draft_message;
use time::OffsetDateTime;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::{
    capability::Extension,
    mail::message_key,
    mutate::{delete_uids, mark_deleted},
    place::{Filing, append_to_role_folder, find_placed_copy, placed_key, resolve_filing_folder},
    store::MailStore,
    target::select_target,
    transport::Connection,
};

/// Stores `draft` in `store`'s Drafts folder carrying whichever of `keywords` the folder
/// keeps, removing the copy named by `replacing`, and returns the new copy's key and those
/// keywords.
///
/// The key is the real one from UIDPLUS `APPENDUID` where the server offers it, else a
/// `Message-ID`-derived key the next Drafts sync resolves. A saved draft keeps its `Bcc`
/// header, so resuming it restores every recipient; it is appended locally and never
/// transmitted.
///
/// # Errors
///
/// A classified [`ProviderError`] if the `APPEND` itself failed, one that needs confirming where
/// its answer was lost: a second `APPEND` could store a second draft. A failure to remove the
/// superseded copy is **not** one (see the module note).
pub(crate) async fn put_draft<S>(
    connection: &mut Connection<S>,
    store: &MailStore,
    draft: &Draft,
    replacing: Option<&ProviderKey>,
    metadata: &MessageMetadata,
) -> ProviderResult<DraftReceipt>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let message = assemble_draft_message(draft, OffsetDateTime::now_utc())?;
    // Best effort, as the removal it is for: a copy not found stays, and a dead connection fails
    // the `APPEND` below before it stores anything.
    let superseded = match replacing {
        Some(key) => locate(connection, store, key).await.unwrap_or(None),
        None => None,
    };
    let placed =
        append_to_role_folder(connection, store, Filing::Drafts, &message, metadata).await?;

    if let Some(superseded) = superseded {
        // Best effort by design: the new copy is stored, and reporting this as a failure
        // would deny a save that was made.
        let _ = discard(connection, &superseded).await;
    }
    let key = placed_key(
        &placed.folder,
        Filing::Drafts.key_prefix(),
        placed.append_uid,
        &draft.message_id,
    );
    Ok(DraftReceipt::stored(key).with_kept(placed.kept))
}

/// Removes a stored draft, reporting an absent one as done.
///
/// # Errors
///
/// A classified [`ProviderError`] on a transport failure, or
/// [`ProviderError::conflict`] if the target folder's `UIDVALIDITY` has moved: the UID
/// now names a different message, and deleting it would delete someone else's mail.
pub(crate) async fn delete_draft<S>(
    connection: &mut Connection<S>,
    store: &MailStore,
    draft: &ProviderKey,
) -> ProviderResult<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    // Nothing there under its `Message-ID`: the state the caller asked for.
    let Some(placed) = locate(connection, store, draft).await? else {
        return Ok(());
    };
    let (_, uid, _) = select_target(connection, &placed).await?;
    // A `UID STORE` naming a UID the folder no longer holds is a no-op, not an error, so a draft
    // that is gone is deleted.
    delete_uids(connection, &uid.to_string()).await
}

/// The key that addresses the stored `draft` directly. One minted without UIDPLUS names it by the
/// `Message-ID` we wrote, so the Drafts folder is searched for it: `None` where it holds none.
async fn locate<S>(
    connection: &mut Connection<S>,
    store: &MailStore,
    draft: &ProviderKey,
) -> ProviderResult<Option<ProviderKey>>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let Some(message_id) = unplaced_message_id(draft) else {
        return Ok(Some(draft.clone()));
    };
    let folder = resolve_filing_folder(connection, store, Filing::Drafts).await?;
    let found = find_placed_copy(connection, &folder, &message_id).await?;
    Ok(found.map(|(validity, uid)| message_key(&folder, validity, uid)))
}

/// Takes a superseded copy away, or marks it `\Deleted` where the server cannot remove one message
/// alone: it was replaced, so an expunge by anyone does what this would have done.
async fn discard<S>(connection: &mut Connection<S>, superseded: &ProviderKey) -> ProviderResult<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let (_, uid, _) = select_target(connection, superseded).await?;
    let set = uid.to_string();
    if connection.negotiated.has(Extension::UidPlus) {
        delete_uids(connection, &set).await
    } else {
        Ok(mark_deleted(connection, &set).await?)
    }
}

/// The `Message-ID` inside a `draft:<id>` key, i.e. one minted for a server without
/// UIDPLUS. `None` for an ordinary `imap:v<validity>:u<uid>@<folder>` key, which
/// addresses its message directly.
fn unplaced_message_id(key: &ProviderKey) -> Option<MessageIdHeader> {
    let prefix = format!("{}:", Filing::Drafts.key_prefix());
    let id = key.as_str().strip_prefix(&prefix)?;
    MessageIdHeader::new(id).ok()
}

#[cfg(test)]
#[path = "drafts_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "drafts_replace_tests.rs"]
mod replace_tests;
