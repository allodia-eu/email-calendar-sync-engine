//! A mailbox searched on the server: the primitives behind a sorted, paged mail query over IMAP.
//!
//! A host with no store of its own asks the server (`docs/design/query-and-engine-direct.md`).
//! IMAP can, where the session offers `SORT` and `ESORT` (RFC 5256, RFC 5267), `ESEARCH`
//! (RFC 4731) and a non-synchronizing literal (RFC 7888): one `UID SORT` answers with the
//! matches, newest arrival first, whatever the search text holds. A session without them offers
//! no search ([`ImapAccount::mail_search`]), which is for the host to know, not to guess.
//!
//! This reads three things of one folder: the matching UIDs ([`MailSearch::search`]), when
//! each arrived ([`MailSearch::arrivals`]) and each one's list metadata
//! ([`MailSearch::messages`]), with the ids [`stream_email`](engine_provider::Provider) gives,
//! so a host can open a hit by id afterwards. What the query matches, and what is refused, is
//! [`crate::search_criteria`]'s; the command and its read are [`crate::mail_search_read`]'s.

use std::sync::Arc;

use engine_core::{ids::MailboxId, mail::Message, time::UtcDateTime};
use engine_provider::{MessageDetail, ProviderError, ProviderResult};
use engine_search::MailQuery;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::{
    capability::Literals, mail_search_read as read, pool::ImapPool, pool_lease::PooledConnection,
    search_criteria::criteria, transport::Connection,
};

/// What the first session of a pool offers beyond the mail every session has.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Offers {
    /// Gmail's `X-GM-EXT-1` (`crate::gmail`).
    pub(crate) gmail: bool,
    /// A server search, and the literal form it sends text with.
    pub(crate) search: Option<Literals>,
}

impl Offers {
    pub(crate) fn of(negotiated: &crate::capability::Negotiated) -> Self {
        Self {
            gmail: negotiated.has(crate::capability::Extension::XGmExt1),
            search: negotiated.mail_search(),
        }
    }
}

/// The matches of a [`MailSearch::search`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct FoundMail {
    /// The folder's `UIDVALIDITY` the UIDs hold under.
    pub validity: u32,
    /// The matching UIDs, newest arrival first.
    pub uids: Vec<u32>,
}

/// One account's mail searched on the server; see the module docs. Cheap to clone, and every
/// call borrows a connection from the account's pool.
pub struct MailSearch<S> {
    pool: Arc<ImapPool<S>>,
    detail: MessageDetail,
    literals: Literals,
}

impl<S> core::fmt::Debug for MailSearch<S> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("MailSearch")
            .field("pool", &self.pool)
            .field("detail", &self.detail)
            .field("literals", &self.literals)
            .finish()
    }
}

impl<S> Clone for MailSearch<S> {
    fn clone(&self) -> Self {
        Self {
            pool: Arc::clone(&self.pool),
            detail: self.detail,
            literals: self.literals,
        }
    }
}

impl<S> MailSearch<S> {
    pub(crate) fn new(pool: Arc<ImapPool<S>>, detail: MessageDetail, literals: Literals) -> Self {
        Self {
            pool,
            detail,
            literals,
        }
    }
}

impl<S> MailSearch<S>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + Sync + 'static,
{
    /// The UIDs in `mailbox` that `query` matches, newest arrival first, with the folder's
    /// `UIDVALIDITY`: [`search_each`](Self::search_each) of one folder.
    ///
    /// Every criterion the query states must hold, and the values of one field are alternatives.
    /// Text is matched as the server matches it, which RFC 9051 §6.4.4 makes a substring where a
    /// server keeps to it (`remin` finds `reminder`); one that matches whole words does not
    /// (`docs/spec-deviations.md`, STALWART-TBD-1). `after` and `before` are the server's
    /// `INTERNALDATE` days (RFC 9051 §6.4.4), in the server's zone, where JMAP's are UTC
    /// midnights: a message near midnight can fall either side of a day on the two.
    ///
    /// # Errors
    ///
    /// `InvalidState` (see [`ProviderError`](engine_provider::ProviderError)), naming what a
    /// server search cannot state, for a location term, an attachment filter, a `mailbox` or
    /// `label` term (a search runs in the folders it is given; resolving those is the caller's),
    /// a keyword that is not an IMAP atom, a NUL, and a term over 4096 bytes on a session with
    /// `LITERAL-` only. Anything the server or the network answered, including a folder that
    /// cannot be opened.
    pub async fn search(
        &self,
        mailbox: &MailboxId,
        query: &MailQuery,
    ) -> ProviderResult<FoundMail> {
        let mut each = self
            .search_each(core::slice::from_ref(mailbox), query)
            .await?;
        each.pop().map_or_else(
            || Err(ProviderError::invalid_state("a search answered no folder")),
            |(_, found)| found,
        )
    }

    /// Each of `mailboxes` searched for `query`, in the order given. One folder's failure (gone,
    /// not selectable) is its own entry, never the whole answer's.
    ///
    /// The folders are not searched one after another: an `EXAMINE` and a `UID SORT` for each are
    /// written in one go and answered in order (RFC 9051 §5.5), so forty folders cost a few
    /// round trips and not eighty. The folders are spread over up to three connections of the
    /// account's pool, the first awaited as any read does and the others only if the pool has a
    /// permit free at that moment. A spare can therefore be one a sync would have used a moment
    /// later, and it is held for the call.
    ///
    /// # Errors
    ///
    /// As [`search`](Self::search) for what the query cannot state, or when no connection could
    /// be had at all. A connection that fails mid-way fails the folders it still had to read.
    pub async fn search_each(
        &self,
        mailboxes: &[MailboxId],
        query: &MailQuery,
    ) -> ProviderResult<Vec<(MailboxId, ProviderResult<FoundMail>)>> {
        let criteria = criteria(query, self.literals)?;
        let Some(first) = mailboxes.first() else {
            return Ok(Vec::new());
        };
        let lanes = lanes(mailboxes.len());
        let mut connections = vec![self.pool.acquire().await?];
        for _ in 1..lanes {
            if let Some(spare) = self.pool.try_acquire_for(first.as_str()).await {
                connections.push(spare);
            }
        }
        let shares = split(mailboxes, connections.len());
        let reads = connections
            .into_iter()
            .zip(shares)
            .map(|(connection, share)| lane(connection, share, &criteria));
        let mut out = Vec::with_capacity(mailboxes.len());
        for answered in futures_util::future::join_all(reads).await {
            out.extend(answered);
        }
        Ok(out)
    }

    /// The `INTERNALDATE` of each of `uids`, as `(uid, arrival)`; a UID gone meanwhile is left
    /// out.
    ///
    /// # Errors
    ///
    /// `NeedsResync` when the folder is no longer at `validity`; anything the server or the
    /// network answered.
    pub async fn arrivals(
        &self,
        mailbox: &MailboxId,
        validity: u32,
        uids: &[u32],
    ) -> ProviderResult<Vec<(u32, UtcDateTime)>> {
        self.on(mailbox, validity, async |connection| {
            Ok(read::arrivals(connection, uids).await?)
        })
        .await
    }

    /// The list metadata of `uids`, in the order given, read at the account's
    /// [`MessageDetail`], with the ids and memberships the folder's `stream_email` gives; a UID
    /// gone meanwhile is left out.
    ///
    /// # Errors
    ///
    /// As [`arrivals`](Self::arrivals).
    pub async fn messages(
        &self,
        mailbox: &MailboxId,
        validity: u32,
        uids: &[u32],
    ) -> ProviderResult<Vec<Message>> {
        let detail = self.detail;
        self.on(mailbox, validity, async |connection| {
            Ok(read::messages(connection, mailbox, validity, uids, detail).await?)
        })
        .await
    }

    /// Runs `work` on a connection with `mailbox` open read-only at `validity`.
    async fn on<T>(
        &self,
        mailbox: &MailboxId,
        validity: u32,
        work: impl AsyncFnOnce(&mut Connection<S>) -> ProviderResult<T>,
    ) -> ProviderResult<T> {
        let name = mailbox.as_str();
        let mut connection = self.pool.acquire_for(name).await?;
        let result = async {
            read::ensure_open(&mut connection, name, validity).await?;
            work(&mut connection).await
        }
        .await;
        connection.settle(result)
    }
}

/// The most connections one search spreads its folders over.
const MAX_LANES: usize = 3;

/// The fewest folders worth a connection of their own.
const FOLDERS_PER_LANE: usize = 8;

/// The most folders one write carries, so one command line of a lane is read back before the
/// next batch is sent and a lane's unread answers stay few.
const BATCH: usize = 20;

/// The lanes `folders` folders are worth: one per [`FOLDERS_PER_LANE`], up to [`MAX_LANES`].
fn lanes(folders: usize) -> usize {
    folders.div_ceil(FOLDERS_PER_LANE).clamp(1, MAX_LANES)
}

/// `folders` as `lanes` runs, as even as can be, in order.
fn split(folders: &[MailboxId], lanes: usize) -> Vec<&[MailboxId]> {
    folders
        .chunks(folders.len().div_ceil(lanes.max(1)).max(1))
        .collect()
}

/// Searches `share` on `connection`, [`BATCH`] folders to a write. A failure of the connection
/// itself fails the folders not yet read, and the connection is not parked again.
async fn lane<S>(
    mut connection: PooledConnection<S>,
    share: &[MailboxId],
    criteria: &str,
) -> Vec<(MailboxId, ProviderResult<FoundMail>)>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + Sync + 'static,
{
    let mut out = Vec::with_capacity(share.len());
    for batch in share.chunks(BATCH) {
        match read::sort_each(&mut connection, batch, criteria).await {
            Ok(found) => out.extend(batch.iter().cloned().zip(found)),
            Err(err) => {
                let err = ProviderError::from(err);
                for folder in share.iter().skip(out.len()) {
                    out.push((
                        folder.clone(),
                        Err(ProviderError::new(err.class(), err.detail())),
                    ));
                }
                connection.discard();
                return out;
            }
        }
    }
    out
}

#[cfg(test)]
#[path = "mail_search_tests.rs"]
mod tests;
