//! What a pass was not told: the messages a server holds and gave no content of.
//!
//! A `UID FETCH` answers for the messages it can. One that was expunged gets no row (RFC 9051
//! §6.4.9), and neither, on some servers, does one the server cannot read, under the same `OK`. The
//! first is gone and the second is not, so a pass never takes a missing row for either. It asks
//! which messages there are ([`Held`]), asks once more for the content of those that gave none
//! ([`ask_again`]), and then does what its reader can use ([`Unread`]): a feed names what is still
//! held and not given, and a stream passes over it.

use std::{collections::BTreeSet, sync::Mutex};

use engine_core::ids::{MailboxId, ProviderKey};
use engine_provider::MessageDetail;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::{
    error::ImapResult,
    mail::message_key,
    metadata_fetch::{STRUCTURE_BATCH, fetch_items},
    parse::FetchRow,
    stream_groups::Group,
    transport::Connection,
    transport_search::DatedSearch,
    whole::{Counted, Effort, Extent, Listing},
};

/// The messages a scan of a folder should find.
#[derive(Debug)]
pub(crate) enum Held {
    /// The ones a listing named.
    Listed(Listing),
    /// Not known yet, only that they are up to this UID. The folder is asked at the first range
    /// with a UID that answered nothing, since a range without one needs no list.
    UpTo {
        /// The highest UID of the scan.
        highest: u32,
        /// What the folder stated before the scan, for one of the whole folder, whose list then is
        /// of all of it too.
        whole_from: Option<Extent>,
    },
}

impl Held {
    /// The messages of `group` that the server holds and that are not in `read`.
    pub(crate) async fn unanswered<S>(
        &mut self,
        conn: &mut Connection<S>,
        group: &Group,
        read: &BTreeSet<u32>,
    ) -> ImapResult<BTreeSet<u32>>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send,
    {
        if matches!(self, Self::UpTo { .. })
            && answers_every_uid(read, group.low, group.high.saturating_add(1))
        {
            return Ok(BTreeSet::new());
        }
        let listed = self.listed(conn).await?;
        Ok(listed
            .uids
            .range(group.low..=group.high)
            .filter(|uid| !read.contains(uid))
            .copied()
            .collect())
    }

    /// The lowest UID from `low` to below `end` that gave nothing and may be a message nobody
    /// listed. `None` where each one is known to be read, or to be no message of the scan's.
    pub(crate) fn untold(&self, read: &BTreeSet<u32>, low: u32, end: u32) -> Option<u32> {
        match self {
            Self::Listed(Listing { proof: None, .. }) => (low..end).find(|uid| !read.contains(uid)),
            _ => None,
        }
    }

    /// Every message the folder holds, for a scan of the whole of it that found `read`: `read`
    /// itself where that is all by count, and with the ones a listing names otherwise.
    pub(crate) async fn present<S>(
        &mut self,
        conn: &mut Connection<S>,
        read: BTreeSet<u32>,
    ) -> ImapResult<Listing>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send,
    {
        if let Self::UpTo {
            whole_from: Some(before),
            ..
        } = *self
            && let Counted::Whole(proof) = conn.count(before, &read, 0).await?
        {
            return Ok(Listing {
                uids: read,
                proof: Some(proof),
            });
        }
        let listed = self.listed(conn).await?;
        Ok(Listing {
            uids: &read | &listed.uids,
            proof: listed.proof,
        })
    }

    async fn listed<S>(&mut self, conn: &mut Connection<S>) -> ImapResult<&Listing>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send,
    {
        if let Self::UpTo {
            highest,
            whole_from,
        } = *self
        {
            let search = DatedSearch {
                highest: whole_from.is_none().then_some(highest),
                ..DatedSearch::default()
            };
            *self = Self::Listed(conn.list_counted(search, Effort::Full).await?);
        }
        match self {
            Self::Listed(listing) => Ok(listing),
            Self::UpTo { .. } => unreachable!("listed above"),
        }
    }
}

/// Whether `read` has every UID from `low` to below `end`, so nothing between them is missing.
pub(crate) fn answers_every_uid(read: &BTreeSet<u32>, low: u32, end: u32) -> bool {
    let width = usize::try_from(end.saturating_sub(low)).unwrap_or(usize::MAX);
    low >= end || read.range(low..end).count() == width
}

/// What a second look at unanswered messages found.
#[derive(Debug, Default)]
pub(crate) struct Again {
    /// Those answered this time, whole.
    pub(crate) rows: Vec<FetchRow>,
    /// Those that gave nothing twice, held or gone.
    pub(crate) unread: BTreeSet<u32>,
}

/// Asks once more for the content of `missing`, apart where the server refuses them together
/// ([`crate::refused`]).
pub(crate) async fn ask_again<S>(
    conn: &mut Connection<S>,
    mut missing: BTreeSet<u32>,
    detail: MessageDetail,
) -> ImapResult<Again>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let mut again = Again::default();
    let per_set = conn.negotiated.within_message_limit(STRUCTURE_BATCH);
    for row in conn
        .uid_fetch_apart(&missing, fetch_items(detail), per_set)
        .await?
    {
        if row.is_message() && missing.remove(&row.uid) {
            again.rows.push(row);
        }
    }
    conn.settle_attachments(&mut again.rows, detail).await?;
    again.unread = missing;
    Ok(again)
}

/// [`ask_again`] for the flags of messages already stored.
pub(crate) async fn ask_state_again<S>(
    conn: &mut Connection<S>,
    mut missing: BTreeSet<u32>,
    items: &str,
) -> ImapResult<Again>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let mut again = Again::default();
    let per_set = conn.negotiated.within_message_limit(STRUCTURE_BATCH);
    for row in conn.uid_fetch_apart(&missing, items, per_set).await? {
        if missing.remove(&row.uid) {
            again.rows.push(row);
        }
    }
    again.unread = missing;
    Ok(again)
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

/// What a pass does about a message the server does not give, once it has asked twice. Either way
/// it goes on, or one message that cannot be read would stop its folder, and never calls the
/// message gone. The cursor moves past it, so no later delta asks for the content.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Unread<'a> {
    /// Passes over it: a chunk has no place to say so. One without content stays unstored, and one
    /// without flags keeps its state.
    PassedOver,
    /// Names it here, before the chunk whose cursor covers it.
    NamedIn(&'a Mutex<Vec<ProviderKey>>),
}

impl Unread<'_> {
    /// Reports those of `uids`, which gave nothing twice, that the server holds: all but the ones a
    /// whole listing shows to be gone.
    ///
    /// # Errors
    ///
    /// Those of the listing.
    pub(crate) async fn report<S>(
        self,
        conn: &mut Connection<S>,
        uids: &BTreeSet<u32>,
        mailbox: &MailboxId,
        uid_validity: u32,
    ) -> ImapResult<()>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send,
    {
        let Self::NamedIn(named) = self else {
            return Ok(());
        };
        let (Some(&lowest), Some(&highest)) = (uids.first(), uids.last()) else {
            return Ok(());
        };
        let search = DatedSearch {
            lowest: Some(lowest),
            highest: Some(highest),
            ..DatedSearch::default()
        };
        let listing = conn.list_counted(search, Effort::Light).await?;
        let held = match listing.proof {
            Some(_) => &listing.uids & uids,
            None => uids.clone(),
        };
        named
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend(keys_of(held, mailbox, uid_validity));
        Ok(())
    }
}
