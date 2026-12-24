//! Importing into an IMAP mailbox: `APPEND` with the message's flags, keywords and
//! `INTERNALDATE` (the `import` feature, `providers.md` → "Import").
//!
//! - **One mailbox per message.** IMAP files a message in exactly one mailbox, so the limits say
//!   one, and a message filed in more is refused before anything is sent.
//! - **One routine stores it** ([`crate::store_message`]), the one a Sent copy and a draft go
//!   through: the keywords the folder keeps by the one rule ([`crate::permanent`]), and the arrival
//!   time as `INTERNALDATE`. A keyword a folder cannot keep is left out and the receipt says so,
//!   since a server may drop it and still answer `OK`; a folder that refuses to be opened takes the
//!   message without its keywords.
//! - **The import cursor is the folder's sync cursor**, read by the same `SELECT` a pass opens it
//!   with, so a delta from it through a provider bound to the folder lists what was stored after
//!   it.
//! - **A batch runs on one connection.** A failure that leaves it unusable ends the batch: the
//!   message in flight is answered by whether its command was whole when the connection went, and
//!   every message after it as not sent.

use std::num::{NonZeroU64, NonZeroUsize};

use async_trait::async_trait;
use engine_core::{
    ids::{AccountId, MailboxId, ProviderKey},
    sync::SyncState,
};
use engine_provider::{
    ProviderError, ProviderResult,
    import::{
        CreationMark, ImportedMessage, MailImportLimits, MailImporter, MessageImport, not_sent,
    },
};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::{
    ImapProvider,
    cursor::{CURSOR_VERSION, MailboxCursor},
    error::ImapError,
    mail::message_key,
    store_message::{FolderKeywords, store_message},
    sync::effective_uid_next,
    transport::Connection,
    transport_append::AppendFailure,
};

#[async_trait]
impl<S: AsyncRead + AsyncWrite + Unpin + Send + Sync + 'static> MailImporter for ImapProvider<S> {
    fn creation_mark(&self, key: &ProviderKey) -> Option<CreationMark> {
        let (mailbox, validity, uid) = crate::mail::parse_message_key(key.as_str())?;
        Some(CreationMark::new(
            format!("v{validity}@{mailbox}"),
            u64::from(uid),
        ))
    }

    async fn mail_import_limits(&self, _account: &AccountId) -> ProviderResult<MailImportLimits> {
        let session = self.session().await?;
        Ok(limits_of(&session))
    }

    async fn import_cursor(
        &self,
        _account: &AccountId,
        mailbox: &MailboxId,
    ) -> ProviderResult<SyncState> {
        let mut session = self.session().await?;
        let cursor = cursor_of(&mut session, mailbox).await;
        Ok(session.settle(cursor)?)
    }

    async fn import_messages(
        &self,
        _account: &AccountId,
        batch: &[MessageImport],
    ) -> Vec<ProviderResult<ImportedMessage>> {
        if batch.is_empty() {
            return Vec::new();
        }
        let mut session = match self.session().await {
            Ok(session) => session,
            Err(err) => return batch.iter().map(|_| Err(not_sent(&err))).collect(),
        };
        let limits = limits_of(&session);
        let mut folders = FolderKeywords::default();
        let mut answers = Vec::with_capacity(batch.len());
        let mut ended = None;
        for message in batch {
            match import_one(&mut session, &limits, &mut folders, message).await {
                Ok(answer) => answers.push(answer),
                Err(ending) => {
                    ended = Some(ending);
                    break;
                }
            }
        }
        // A connection that failed is never parked, even when the failure fell on the batch's
        // last message: the next borrower would inherit a dead socket.
        if let Some(ending) = ended {
            session.discard();
            let unsent = batch.len() - answers.len() - 1;
            let rest: Vec<_> = (0..unsent).map(|_| Err(not_sent(&ending))).collect();
            answers.push(Err(ending));
            answers.extend(rest);
        }
        answers
    }
}

/// What the session's server states: one mailbox per message, and its `APPENDLIMIT`.
fn limits_of<S>(session: &Connection<S>) -> MailImportLimits {
    let limits = MailImportLimits::new(NonZeroUsize::MIN);
    match session.negotiated.append_limit().and_then(NonZeroU64::new) {
        Some(max) => limits.with_max_message_size(max),
        None => limits,
    }
}

/// `mailbox`'s sync cursor now, opened as a pass opens it: with `CONDSTORE` where the session
/// enabled QRESYNC, so the cursor carries the `HIGHESTMODSEQ` a QRESYNC delta starts from.
async fn cursor_of<S>(
    session: &mut Connection<S>,
    mailbox: &MailboxId,
) -> Result<SyncState, ImapError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let select = if session.qresync_enabled() {
        session.select_condstore(mailbox.as_str()).await?
    } else {
        session.select(mailbox.as_str()).await?
    };
    let uid_next = effective_uid_next(session, &select).await?;
    Ok(MailboxCursor {
        uid_validity: select.uid_validity,
        uid_next,
        highest_modseq: select.highest_modseq,
        backfill_low: None,
        // It stands for what is stored after it, so nothing before it is left to reconcile, and
        // a QRESYNC delta from it lists the imports alone.
        reconciled: true,
        version: CURSOR_VERSION,
        band_low: None,
        lost: false,
    }
    .encode())
}

/// Imports one message. `Ok` carries its answer, a refusal included; `Err` is the answer of a
/// failure that left the connection unusable, which ends the batch.
async fn import_one<S>(
    session: &mut Connection<S>,
    limits: &MailImportLimits,
    folders: &mut FolderKeywords,
    message: &MessageImport,
) -> Result<ProviderResult<ImportedMessage>, ProviderError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    if let Err(refused) = limits.check(message) {
        return Ok(Err(refused));
    }
    let mailbox = message
        .mailboxes
        .iter()
        .next()
        .expect("a membership is never empty");
    match store_message(
        session,
        folders,
        mailbox.as_str(),
        &[],
        &message.metadata,
        message.raw.as_bytes(),
    )
    .await
    {
        Ok(stored) => {
            let key = stored
                .append_uid
                .map(|(validity, uid)| message_key(mailbox.as_str(), validity, uid));
            Ok(Ok(ImportedMessage::created(key).with_kept(stored.kept)))
        }
        Err(AppendFailure::NotStored(refused)) if matches!(&refused, ImapError::No(reply) if reply.opens_with("TOOBIG")) => {
            Ok(Err(refused.carrying(ProviderError::item_unavailable(
                "the target refused the message as too large",
            ))))
        }
        Err(AppendFailure::NotStored(refused @ (ImapError::No(_) | ImapError::Bad(_)))) => {
            Ok(Err(refused.into()))
        }
        Err(AppendFailure::NotStored(lost)) => Err(lost.into()),
        Err(unanswered @ AppendFailure::Unanswered(_)) => Err(unanswered.into_error().into()),
    }
}

#[cfg(test)]
#[path = "import_tests.rs"]
mod tests;
