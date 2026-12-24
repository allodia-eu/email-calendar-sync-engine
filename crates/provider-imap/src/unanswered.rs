//! What a pass was not told: the messages a server holds and gave no content of.
//!
//! A `UID FETCH` answers for the messages it can. One that was expunged gets no row (RFC 9051
//! §6.4.9), and neither, on some servers, does one the server cannot read, under the same `OK`. The
//! first is gone and the second is not, so a pass never takes a missing row for either. It asks
//! which messages there are ([`Held`]), asks once more for the content of those that gave none
//! ([`ask_again`]), and names what is still held and still not given ([`Unread`]).

use std::{collections::BTreeSet, sync::Mutex};

use engine_core::ids::{MailboxId, ProviderKey};
use engine_provider::{MessageDetail, ProviderError};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::{
    error::ImapResult,
    mail::message_key,
    metadata_fetch::{STRUCTURE_BATCH, structure_sets},
    parse::FetchRow,
    stream_groups::Group,
    transport::Connection,
    transport_search::DatedSearch,
};

/// The messages a scan of a folder should find.
#[derive(Debug)]
pub(crate) enum Held {
    /// The ones a search named.
    Listed(BTreeSet<u32>),
    /// Not known yet, only that they are up to this UID. The folder is asked at the first range
    /// with a UID that answered nothing, since a range without one needs no list.
    UpTo {
        /// The highest UID of the scan.
        highest: u32,
        /// Whether the scan is of the whole folder, so the list is too.
        whole: bool,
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
            .range(group.low..=group.high)
            .filter(|uid| !read.contains(uid))
            .copied()
            .collect())
    }

    /// Every message the folder holds, for a scan of the whole of it that found `read`: `read`
    /// itself where that is shown to be all ([`Connection::holds_no_other_than`]), and with the
    /// ones a search names otherwise.
    pub(crate) async fn present<S>(
        &mut self,
        conn: &mut Connection<S>,
        read: BTreeSet<u32>,
    ) -> ImapResult<BTreeSet<u32>>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send,
    {
        if matches!(self, Self::UpTo { .. }) && conn.holds_no_other_than(&read) {
            return Ok(read);
        }
        let mut present = read;
        present.extend(self.listed(conn).await?);
        Ok(present)
    }

    async fn listed<S>(&mut self, conn: &mut Connection<S>) -> ImapResult<&BTreeSet<u32>>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send,
    {
        if let Self::UpTo { highest, whole } = *self {
            let search = DatedSearch {
                highest: (!whole).then_some(highest),
                ..DatedSearch::default()
            };
            let uids = conn.uid_search_dated(search).await?;
            *self = Self::Listed(uids.into_iter().collect());
        }
        match self {
            Self::Listed(uids) => Ok(uids),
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
    /// Those the server holds and gave no content of, twice.
    pub(crate) unread: Vec<u32>,
}

/// Asks once more for the content of `missing`, and which of those that still give none the server
/// holds.
///
/// # Errors
///
/// Those of the commands, and of [`Connection::uid_search_dated`].
pub(crate) async fn ask_again<S>(
    conn: &mut Connection<S>,
    missing: BTreeSet<u32>,
    detail: MessageDetail,
) -> ImapResult<Again>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let mut again = Again::default();
    let mut missing = missing;
    for set in sets_of(conn, &missing) {
        for row in conn.uid_fetch_metadata(&set, detail).await? {
            if row.is_message() && missing.remove(&row.uid) {
                again.rows.push(row);
            }
        }
    }
    again.unread = still_held(conn, &missing).await?;
    Ok(again)
}

/// [`ask_again`] for the flags of messages already stored: their rows, and those that gave none
/// twice and are still held.
pub(crate) async fn ask_state_again<S>(
    conn: &mut Connection<S>,
    mut missing: BTreeSet<u32>,
    items: &str,
) -> ImapResult<Again>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let mut again = Again::default();
    for set in sets_of(conn, &missing) {
        for row in conn.uid_fetch(&set, items).await? {
            if missing.remove(&row.uid) {
                again.rows.push(row);
            }
        }
    }
    again.unread = still_held(conn, &missing).await?;
    Ok(again)
}

fn sets_of<S>(conn: &Connection<S>, uids: &BTreeSet<u32>) -> Vec<String> {
    let per_set = conn.negotiated.within_message_limit(STRUCTURE_BATCH);
    structure_sets(uids.iter().copied().collect(), per_set)
}

/// Those of `uids` the server holds now.
async fn still_held<S>(conn: &mut Connection<S>, uids: &BTreeSet<u32>) -> ImapResult<Vec<u32>>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let (Some(&lowest), Some(&highest)) = (uids.first(), uids.last()) else {
        return Ok(Vec::new());
    };
    let search = DatedSearch {
        lowest: Some(lowest),
        highest: Some(highest),
        ..DatedSearch::default()
    };
    let held = conn.uid_search_dated(search).await?;
    Ok(held.into_iter().filter(|uid| uids.contains(uid)).collect())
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

/// What a pass does about messages the server holds and gave no content of. Either way no cursor
/// is stored past them by a caller that keeps the rule: no later pass would ask for them.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Unread<'a> {
    /// Fails, once what it did read has gone out: a chunk has no place to name them.
    Fails,
    /// Names them here, before the chunk whose cursor covers them, and goes on.
    NamedIn(&'a Mutex<Vec<ProviderKey>>),
}

impl Unread<'_> {
    /// Reports `keys`, if there are any.
    ///
    /// # Errors
    ///
    /// A `Permanent` [`ProviderError`] for [`Unread::Fails`].
    pub(crate) fn report(self, keys: Vec<ProviderKey>) -> Result<(), ProviderError> {
        match self {
            _ if keys.is_empty() => Ok(()),
            Self::Fails => Err(ProviderError::permanent(format!(
                "{} of the messages the server holds cannot be read",
                keys.len()
            ))),
            Self::NamedIn(named) => {
                named
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .extend(keys);
                Ok(())
            }
        }
    }
}
