//! Placing a message in a role folder by `APPEND`: the Sent copy of a delivered send and
//! the body of `save_draft`.
//!
//! Split from [`crate::filing`] (which owns the SMTP submission around it) because the
//! placement can run on **two different connections**: a pooled one first, and — when that
//! one is dead — another proved alive. Everything here is therefore free
//! functions over a [`Connection<S>`] rather than methods on the provider, so one
//! implementation serves both. The `APPEND` itself, and which keywords ride it, is
//! [`crate::store_message`]'s, the routine an import stores with too.

use engine_core::{
    ids::{MessageIdHeader, ProviderKey},
    mail::{MailboxRole, MessageMetadata},
};
use engine_provider::ProviderResult;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::{
    error::ImapResult,
    mail::{keyword_to_flag, mailbox_from_list, message_key},
    mailbox_write::carries_code,
    parse::SelectData,
    store::MailStore,
    store_message::{FolderKeywords, store_message},
    transport::Connection,
    transport_append::AppendFailure,
    transport_command::quote,
};

/// Where a placement put the copy, and what of the metadata asked for it carries.
#[derive(Debug)]
pub(crate) struct Placed {
    /// The folder, decoded.
    pub(crate) folder: String,
    /// `(UIDVALIDITY, UID)` of the copy, when the server said.
    pub(crate) append_uid: Option<(u32, u32)>,
    /// Of the metadata asked for, what the copy carries: the keywords the folder keeps
    /// ([`crate::permanent`]), never an arrival time (the server stamps a new copy's).
    pub(crate) kept: MessageMetadata,
}

/// Where a placed copy is filed. One value ties together the SPECIAL-USE role used
/// to resolve the server's real folder, the conventional folder name to fall back
/// to, and the fallback key prefix — so the three can never desync.
#[derive(Clone, Copy)]
pub(crate) enum Filing {
    Sent,
    Drafts,
}

impl Filing {
    /// The RFC 6154 SPECIAL-USE role identifying this folder on the server.
    fn role(self) -> MailboxRole {
        match self {
            Self::Sent => MailboxRole::Sent,
            Self::Drafts => MailboxRole::Drafts,
        }
    }

    /// The conventional folder name to create and use when the server advertises no
    /// folder with [`Self::role`].
    pub(crate) fn default_folder(self) -> &'static str {
        match self {
            Self::Sent => "Sent",
            Self::Drafts => "Drafts",
        }
    }

    /// The prefix of the `Message-ID`-derived fallback key (when no UIDPLUS).
    pub(crate) fn key_prefix(self) -> &'static str {
        match self {
            Self::Sent => "sent",
            Self::Drafts => "draft",
        }
    }

    /// The flags the filing itself sets on the copy, whatever was asked: a Sent copy is read,
    /// a draft is a read draft. Never reported as kept unless asked for too.
    pub(crate) fn role_flags(self) -> &'static [&'static str] {
        match self {
            Self::Sent => &["\\Seen"],
            Self::Drafts => &["\\Draft", "\\Seen"],
        }
    }
}

/// What a role filing asks of `asked`: all of it but the arrival time, which the server stamps
/// on a copy it stores now.
fn undated(asked: &MessageMetadata) -> MessageMetadata {
    let mut undated = asked.clone();
    undated.received_at = None;
    undated
}

/// Resolves the real folder for `filing` in `store` — its folder carrying the matching
/// SPECIAL-USE role, else the conventional name (created if missing) — and stores `message`
/// there with the filing's own flags plus whatever of `asked` the folder keeps
/// ([`store_message`]).
///
/// Asking for keywords costs a `SELECT`, the only way to read `PERMANENTFLAGS`; asking for
/// none costs nothing. A folder that refuses the `SELECT` gets the copy without them: they
/// are never worth the copy.
///
/// # Errors
///
/// A classified [`ProviderError`](engine_provider::ProviderError) on a transport failure or
/// a rejected `LIST`/`APPEND`.
pub(crate) async fn append_to_role_folder<S>(
    connection: &mut Connection<S>,
    store: &MailStore,
    filing: Filing,
    message: &[u8],
    asked: &MessageMetadata,
) -> ProviderResult<Placed>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let folder = resolve_filing_folder(connection, store, filing).await?;
    let stored = store_message(
        connection,
        &mut FolderKeywords::default(),
        &folder,
        filing.role_flags(),
        &undated(asked),
        message,
    )
    .await
    .map_err(AppendFailure::into_error)?;
    Ok(Placed {
        folder,
        append_uid: stored.append_uid,
        kept: stored.kept,
    })
}

/// The folder `filing` places into: `store`'s folder carrying the role, else the
/// conventional name **inside that store**, created if it does not exist (an "already
/// exists" rejection is ignored), with the role where the server advertises
/// `CREATE-SPECIAL-USE`.
///
/// Qualified by the store because an unqualified fallback resolves in the credential's own
/// namespace: a shared mailbox with no `\Sent` would otherwise have its sent copy filed —
/// and on some servers created — among the credential's own folders.
///
/// # Errors
///
/// A classified [`ProviderError`](engine_provider::ProviderError) on a `LIST` failure.
pub(crate) async fn resolve_filing_folder<S>(
    connection: &mut Connection<S>,
    store: &MailStore,
    filing: Filing,
) -> ProviderResult<String>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    if let Some(name) = resolve_role_folder(connection, store, filing.role()).await? {
        return Ok(name);
    }
    let name = store.qualify(filing.default_folder());
    // Made with its role where the server can give one (RFC 6154 §3), so this client and every
    // other finds it by the role next time, whatever it is called. The copy needs a folder more
    // than the folder needs its role, so any refusal but "already there" falls back to the
    // plain `CREATE`. Never unadvertised: Dovecot would take it and drop the role (DOVECOT-1).
    let role = filing.role();
    let attribute = connection
        .negotiated
        .may_create_with_role()
        .then(|| role.as_imap_special_use())
        .flatten();
    let made = match attribute {
        Some(attribute) => match connection.create(&name, Some(attribute)).await {
            Ok(()) => true,
            // There already, without the role: a plain `CREATE` would only be refused again.
            Err(err) => carries_code(&err, "ALREADYEXISTS"),
        },
        None => false,
    };
    if !made {
        let _ = connection.create(&name, None).await;
    }
    Ok(name)
}

/// Finds `store`'s folder carrying `role` (RFC 6154 SPECIAL-USE); `None` when it has none.
///
/// Only `store`'s folders are candidates. A flat `LIST` interleaves every principal's, and
/// both a shared mailbox and the credential carry a `\Sent` — which one came first would be
/// the server's listing order deciding whose Sent Items receive the copy.
///
/// Returns the **decoded** name, the same form a [`Mailbox`](engine_core::mail::Mailbox)
/// id carries, so a message key built from it matches the one the folder list produced.
/// [`crate::transport`] re-encodes it for the `SELECT`/`APPEND` that follow.
async fn resolve_role_folder<S>(
    connection: &mut Connection<S>,
    store: &MailStore,
    role: MailboxRole,
) -> ImapResult<Option<String>>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let modified_utf7 = connection.names_are_modified_utf7();
    let rows = connection.list(&store.list_pattern()).await?;
    Ok(rows
        .iter()
        .filter_map(|row| {
            let mailbox = mailbox_from_list(row, modified_utf7)?;
            let selectable = mailbox.selectable;
            store.adopt(mailbox, selectable)
        })
        .find(|mailbox| mailbox.role.as_ref() == Some(&role))
        .map(|mailbox| mailbox.id.as_str().to_owned()))
}

/// Places `message` for `filing` **only if a copy of `message_id` is not already there**.
///
/// The idempotent form of [`append_to_role_folder`], for every attempt after the first: a
/// retry cannot know whether the attempt it is repeating reached the server, and `APPEND`
/// would happily make a second copy. The first attempt of a send skips the probe, since the
/// copy definitionally is not there yet and a `SELECT` + `SEARCH` on every send is not free.
///
/// # Errors
///
/// A classified [`ProviderError`](engine_provider::ProviderError) on a transport failure or
/// a rejected `LIST`/`SELECT`/`SEARCH`/`APPEND`.
///
/// A copy already there is given the keywords asked for too, those the folder keeps: the
/// attempt that placed it may not have set them, and `+FLAGS` is idempotent. A `STORE` that
/// fails leaves them out rather than failing the placement.
pub(crate) async fn place_if_absent<S>(
    connection: &mut Connection<S>,
    store: &MailStore,
    filing: Filing,
    message_id: &MessageIdHeader,
    message: &[u8],
    asked: &MessageMetadata,
) -> ProviderResult<Placed>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let folder = resolve_filing_folder(connection, store, filing).await?;
    let (selected, existing) = probe_placed_copy(connection, &folder, message_id).await?;
    let asked = undated(asked);
    if let Some((_, uid)) = existing {
        let mut keywords = selected.permanent.keepable(&asked.keywords);
        if !keywords.is_empty() {
            let flags: Vec<String> = keywords.iter().map(keyword_to_flag).collect();
            let item = format!("+FLAGS.SILENT ({})", flags.join(" "));
            if connection.uid_store(&uid.to_string(), &item).await.is_err() {
                keywords.clear();
            }
        }
        return Ok(Placed {
            folder,
            append_uid: existing,
            kept: MessageMetadata::default().with_keywords(keywords),
        });
    }
    // The probe's `SELECT` already said what the folder keeps.
    let mut folders = FolderKeywords::default();
    folders.record(&folder, selected.permanent);
    let stored = store_message(
        connection,
        &mut folders,
        &folder,
        filing.role_flags(),
        &asked,
        message,
    )
    .await
    .map_err(AppendFailure::into_error)?;
    Ok(Placed {
        folder,
        append_uid: stored.append_uid,
        kept: stored.kept,
    })
}

/// Looks for an already-placed copy of `message_id` in `folder`, returning its
/// `(UIDVALIDITY, UID)`.
///
/// This is what makes retrying a failed placement safe. `APPEND` is not idempotent: a first
/// attempt that reached the server and committed but whose response was lost would, on a
/// blind retry, leave the user two copies in Sent. Searching by the `Message-ID` we
/// generated — unique per submission — turns the retry into "place it if it is not already
/// there".
///
/// # Errors
///
/// A classified [`ProviderError`](engine_provider::ProviderError) on a `SELECT`/`SEARCH`
/// failure. A server that cannot search headers is not an error at this layer — it returns
/// no match, and the caller treats "unknown" as "not placed".
pub(crate) async fn find_placed_copy<S>(
    connection: &mut Connection<S>,
    folder: &str,
    message_id: &MessageIdHeader,
) -> ProviderResult<Option<(u32, u32)>>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    Ok(probe_placed_copy(connection, folder, message_id).await?.1)
}

/// [`find_placed_copy`], also returning what the `SELECT` said about the folder.
async fn probe_placed_copy<S>(
    connection: &mut Connection<S>,
    folder: &str,
    message_id: &MessageIdHeader,
) -> ProviderResult<(SelectData, Option<(u32, u32)>)>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let selected = connection.select(folder).await?;
    // The header value is server-facing input only in the sense that we minted it; quote it
    // anyway, so a `Message-ID` carrying a quote or backslash cannot break the command.
    let criteria = format!("HEADER Message-ID {}", quote(message_id.as_str()));
    let uids = connection.uid_search_any(&criteria).await?;
    // A duplicate would mean an earlier retry already doubled it; the highest UID is the
    // one a later sync will settle on either way.
    let found = uids.iter().max().map(|uid| (selected.uid_validity, *uid));
    Ok((selected, found))
}

/// The key for a message just placed in `folder`: the real key from UIDPLUS `APPENDUID`,
/// else a `Message-ID`-derived `{prefix}:<id>` key that the next sync of that folder
/// resolves.
pub(crate) fn placed_key(
    folder: &str,
    prefix: &str,
    append_uid: Option<(u32, u32)>,
    message_id: &MessageIdHeader,
) -> ProviderKey {
    match append_uid {
        Some((validity, uid)) => message_key(folder, validity, uid),
        None => ProviderKey::new(format!("{prefix}:{}", message_id.as_str()))
            .expect("a Message-ID-derived placement key is never empty"),
    }
}

#[cfg(test)]
#[path = "place_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "place_keyword_tests.rs"]
mod keyword_tests;
