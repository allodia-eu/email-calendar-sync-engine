//! Mail a server holds and does not give.
//!
//! A `UID FETCH` gives no row for a message that is gone (RFC 9051 §6.4.9), and some servers give
//! none, under the same `OK`, for one they cannot read. So at its end a pass compares what it read
//! with what the folder holds ([`Connection::held`]) and asks for what is missing once more. A
//! message still without content is passed over, or one of them would stop its folder. It counts as
//! present, the feed names it, and the pass ends unproven.
//!
//! A server that refuses a whole command with a `NO` is asked for its messages one at a time
//! ([`Connection::uid_fetch_each`]).

use std::collections::BTreeSet;

use engine_core::ids::{MailboxId, ProviderKey};
use engine_provider::MessageDetail;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::{
    error::{ImapError, ImapResult, ServerReply},
    mail::message_key,
    metadata_fetch::STRUCTURE_BATCH,
    parse::FetchRow,
    sync::uid_set_spec,
    transport::Connection,
};

impl<S: AsyncRead + AsyncWrite + Unpin + Send> Connection<S> {
    /// The rows of `uids`, each asked for by itself, after the server answered `refusal` to all of
    /// them.
    ///
    /// One refused again is left out, but only where the server answers for others, here or as
    /// `others_answered` says: a server that gives nothing for now refuses each of them too.
    ///
    /// # Errors
    ///
    /// Those of the commands, and the refusal where no message was answered or where it says that
    /// it is for now.
    pub(crate) async fn uid_fetch_each(
        &mut self,
        uids: impl IntoIterator<Item = u32>,
        items: &str,
        others_answered: bool,
        mut refusal: ServerReply,
    ) -> ImapResult<Vec<FetchRow>> {
        if is_for_now(&refusal) {
            return Err(ImapError::No(refusal));
        }
        let mut rows = Vec::new();
        for uid in uids {
            match self.uid_fetch(&uid.to_string(), items).await {
                Ok(answer) => rows.extend(answer),
                Err(ImapError::No(reply)) if !is_for_now(&reply) => refusal = reply,
                Err(err) => return Err(err),
            }
        }
        if rows.is_empty() && !others_answered {
            return Err(ImapError::No(refusal));
        }
        Ok(rows)
    }

    /// [`uid_fetch_each`](Self::uid_fetch_each) of the messages in `set` that are not in `read`,
    /// which are the others the server answered for.
    pub(crate) async fn uid_fetch_rest(
        &mut self,
        set: &str,
        items: &str,
        read: &BTreeSet<u32>,
        refusal: ServerReply,
    ) -> ImapResult<Vec<FetchRow>> {
        let mut rest = self.uid_search_any(&format!("UID {set}")).await?;
        rest.retain(|uid| !read.contains(uid));
        self.uid_fetch_each(rest, items, !read.is_empty(), refusal)
            .await
    }

    /// Asks once more for the content of `missing`, which the folder holds, and notes those that
    /// still give none in [`withheld`](Self::withheld). `read` is what the server answered for.
    ///
    /// # Errors
    ///
    /// Those of the commands, and of [`uid_fetch_each`](Self::uid_fetch_each).
    pub(crate) async fn ask_again(
        &mut self,
        mut missing: BTreeSet<u32>,
        read: &BTreeSet<u32>,
        mailbox: &MailboxId,
        uid_validity: u32,
        detail: MessageDetail,
    ) -> ImapResult<Vec<FetchRow>> {
        let per_set = self.negotiated.within_message_limit(STRUCTURE_BATCH);
        let uids: Vec<u32> = missing.iter().copied().collect();
        let sets: Vec<String> = uids.chunks(per_set).map(uid_set_spec).collect();
        let mut rows = self.uid_fetch_metadata_sets(&sets, read, detail).await?;
        rows.retain(|row| row.is_message() && missing.remove(&row.uid));
        self.withheld
            .extend(keys_of(missing, mailbox, uid_validity));
        Ok(rows)
    }
}

/// Whether a `NO` says that the command may pass if asked again: another session holds what it
/// needs, a part of the server is down, or there were too many requests (RFC 5530 §3).
fn is_for_now(reply: &ServerReply) -> bool {
    ["INUSE", "UNAVAILABLE", "LIMIT"]
        .iter()
        .any(|code| reply.opens_with(code))
}

/// The keys of `uids` in `mailbox`.
pub(crate) fn keys_of(
    uids: impl IntoIterator<Item = u32>,
    mailbox: &MailboxId,
    uid_validity: u32,
) -> Vec<ProviderKey> {
    uids.into_iter()
        .map(|uid| message_key(mailbox.as_str(), uid_validity, uid))
        .collect()
}
