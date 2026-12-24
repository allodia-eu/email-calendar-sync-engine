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
    error::{ImapError, ImapResult},
    mail::message_key,
    metadata_fetch::{STRUCTURE_BATCH, structure_sets},
    parse::FetchRow,
    stream_groups::Group,
    transport::Connection,
    transport_search::{DatedSearch, Listing},
};

/// The messages a scan of a folder should find.
#[derive(Debug)]
pub(crate) enum Held {
    /// The ones a search named.
    Listed(Listing),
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
        unread: Unread<'_>,
    ) -> ImapResult<BTreeSet<u32>>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send,
    {
        if matches!(self, Self::UpTo { .. })
            && answers_every_uid(read, group.low, group.high.saturating_add(1))
        {
            return Ok(BTreeSet::new());
        }
        let listed = self.listed(conn, unread).await?;
        Ok(listed
            .uids
            .range(group.low..=group.high)
            .filter(|uid| !read.contains(uid))
            .copied()
            .collect())
    }

    /// Every message the folder holds, for a scan of the whole of it that found `read`: `read`
    /// itself where that is shown to be all ([`Connection::holds_no_other_than`]), and with the
    /// ones a search names otherwise. `None` when no search named them all.
    pub(crate) async fn present<S>(
        &mut self,
        conn: &mut Connection<S>,
        read: BTreeSet<u32>,
        unread: Unread<'_>,
    ) -> ImapResult<Option<BTreeSet<u32>>>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send,
    {
        if matches!(self, Self::UpTo { .. }) && conn.holds_no_other_than(&read) {
            return Ok(Some(read));
        }
        let listed = self.listed(conn, unread).await?;
        Ok(listed.whole.then(|| &read | &listed.uids))
    }

    async fn listed<S>(
        &mut self,
        conn: &mut Connection<S>,
        unread: Unread<'_>,
    ) -> ImapResult<&Listing>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send,
    {
        if let Self::UpTo { highest, whole } = *self {
            let search = DatedSearch {
                highest: (!whole).then_some(highest),
                ..DatedSearch::default()
            };
            let listing = conn.uid_search_dated(search).await?;
            unread.goes_on_after(&listing)?;
            *self = Self::Listed(listing);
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

/// Asks once more for the content of `missing`.
pub(crate) async fn ask_again<S>(
    conn: &mut Connection<S>,
    mut missing: BTreeSet<u32>,
    detail: MessageDetail,
) -> ImapResult<Again>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let mut again = Again::default();
    for set in sets_of(conn, &missing) {
        for row in conn.uid_fetch_metadata(&set, detail).await? {
            if row.is_message() && missing.remove(&row.uid) {
                again.rows.push(row);
            }
        }
    }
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
    for set in sets_of(conn, &missing) {
        for row in conn.uid_fetch(&set, items).await? {
            if missing.remove(&row.uid) {
                again.rows.push(row);
            }
        }
    }
    again.unread = missing;
    Ok(again)
}

fn sets_of<S>(conn: &Connection<S>, uids: &BTreeSet<u32>) -> Vec<String> {
    let per_set = conn.negotiated.within_message_limit(STRUCTURE_BATCH);
    structure_sets(uids.iter().copied().collect(), per_set)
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

/// What a pass does about what the server does not tell it, once it has asked twice.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Unread<'a> {
    /// Goes on: a chunk has no place to say so, and one message that cannot be read must not stop
    /// its folder. A message without content stays unstored, one without flags keeps its state, and
    /// neither is called gone. The cursor moves past them, so no later delta asks for the content.
    /// Where the messages held could not be listed, the pass removes nothing and its cursor has the
    /// next one list the folder.
    PassedOver,
    /// Names the messages here, before the chunk whose cursor covers them, and goes on. Where the
    /// messages held could not be listed there may be some it cannot name, so the pass fails.
    NamedIn(&'a Mutex<Vec<ProviderKey>>),
}

impl Unread<'_> {
    /// Whether the pass goes on knowing `listing` alone.
    ///
    /// # Errors
    ///
    /// [`ImapError::Incomplete`] for [`Unread::NamedIn`] and a listing that is not whole.
    pub(crate) fn goes_on_after(self, listing: &Listing) -> ImapResult<()> {
        if listing.whole {
            Ok(())
        } else {
            self.short_of_a_list()
        }
    }

    /// Whether the pass goes on without a whole list of the messages held.
    ///
    /// # Errors
    ///
    /// [`ImapError::Incomplete`] for [`Unread::NamedIn`].
    pub(crate) fn short_of_a_list(self) -> ImapResult<()> {
        match self {
            Self::PassedOver => Ok(()),
            Self::NamedIn(_) => Err(ImapError::Incomplete(
                "it named fewer messages than the mailbox has",
            )),
        }
    }

    /// Reports those of `uids`, which gave nothing twice, that the server holds.
    ///
    /// # Errors
    ///
    /// Those of the command, and of [`goes_on_after`](Self::goes_on_after).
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
        let held = conn.uid_search_dated(search).await?;
        self.goes_on_after(&held)?;
        let keys = keys_of(&held.uids & uids, mailbox, uid_validity);
        named
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend(keys);
        Ok(())
    }
}
