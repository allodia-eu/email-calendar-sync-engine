//! What a pass was not told: the messages a server holds and gave no content of.
//!
//! A `UID FETCH` answers for the messages it can. One that was expunged gets no row (RFC 9051
//! §6.4.9), and neither, on some servers, does one the server cannot read, under the same `OK`. The
//! first is gone and the second is not, so a pass never takes a missing row for either. It asks
//! which messages there are ([`Held`]), asks once more for the content of those that gave none
//! ([`ask_again`]), and then names what is still held and not given, and goes on ([`Ungiven`]).
//!
//! **None of this is for an answer that came and could not be read.** That fails the pass where it
//! is parsed ([`crate::parse::parse_fetch`]): asking again would hide a fault of the reader's.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Mutex, PoisonError},
};

use engine_core::ids::{MailboxId, ProviderKey};
use engine_provider::{EmailChunk, MessageDetail, NotGiven, NotGivenReason};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::{
    error::{ImapError, ImapResult},
    mail::message_key,
    metadata_fetch::{STRUCTURE_BATCH, fetch_items},
    parse::FetchRow,
    refused::{Apart, Order},
    stream_groups::Group,
    transport::Connection,
    transport_search::DatedSearch,
    whole::{Counted, Effort, Extent, Listing},
};

/// The messages a scan of a folder should find.
#[derive(Debug)]
pub(crate) enum Held<'s> {
    /// The ones a listing named, and the search it was made with.
    Listed(Listing, DatedSearch<'s>),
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

impl Held<'_> {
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
            Self::Listed(Listing { proof: None, .. }, _) => {
                (low..end).find(|uid| !read.contains(uid))
            }
            _ => None,
        }
    }

    /// Whether a listing came short, so that the server may hold a message of the scan's that no
    /// one named.
    pub(crate) fn is_short(&self) -> bool {
        matches!(self, Self::Listed(Listing { proof: None, .. }, _))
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

    /// Lists the scan's messages up to `high` once more where the first listing came short: a
    /// server that was short for a moment then costs the pass nothing else. `known` are the
    /// messages read or asked for twice. The others the new listing names are asked for here, if
    /// one command holds them. What it cannot settle leaves the listing short.
    ///
    /// # Errors
    ///
    /// Those of the commands, but for a refusal to list.
    pub(crate) async fn list_again<S>(
        &mut self,
        conn: &mut Connection<S>,
        known: &BTreeSet<u32>,
        high: u32,
        detail: MessageDetail,
    ) -> ImapResult<Again>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send,
    {
        let Self::Listed(short, search) = self else {
            return Ok(Again::default());
        };
        if short.proof.is_some() {
            return Ok(Again::default());
        }
        let whole = conn.list_counted(*search, Effort::Full).await?;
        let late: BTreeSet<u32> = whole
            .uids
            .range(..=high)
            .filter(|uid| !known.contains(uid))
            .copied()
            .collect();
        let per_set = conn.negotiated.within_message_limit(STRUCTURE_BATCH);
        if whole.proof.is_none() || late.len() > per_set {
            return Ok(Again::default());
        }
        let again = ask_again(conn, late, detail).await?;
        if again.stopped.is_none() {
            *short = whole;
        }
        Ok(again)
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
            let listing = conn.list_counted(search, Effort::Full).await?;
            *self = Self::Listed(listing, search);
        }
        match self {
            Self::Listed(listing, _) => Ok(listing),
            Self::UpTo { .. } => unreachable!("listed above"),
        }
    }
}

/// Whether `read` has every UID from `low` to below `end`, so nothing between them is missing.
pub(crate) fn answers_every_uid(read: &BTreeSet<u32>, low: u32, end: u32) -> bool {
    let width = usize::try_from(end.saturating_sub(low)).unwrap_or(usize::MAX);
    low >= end || read.range(low..end).count() == width
}

/// Messages that gave nothing twice, held or gone, and what the server did about each.
pub(crate) type Unread = BTreeMap<u32, NotGivenReason>;

/// What a second look at unanswered messages found.
#[derive(Debug, Default)]
pub(crate) struct Again {
    /// Those answered this time, whole.
    pub(crate) rows: Vec<FetchRow>,
    pub(crate) unread: Unread,
    pub(crate) stopped: Option<Stopped>,
}

/// Where the server stopped answering: more messages close the session than one pass opens sessions
/// for, or it refuses for now ([`crate::refused`]). The pass fails, and keeps what is below.
#[derive(Debug)]
pub(crate) struct Stopped {
    /// The lowest message whose content is not settled. Every one below it is.
    pub(crate) at: u32,
    pub(crate) refusal: ImapError,
}

/// The next messages that a second look settled.
#[derive(Debug)]
pub(crate) struct Piece {
    /// Those answered, whole.
    pub(crate) rows: Vec<FetchRow>,
    /// Those that gave nothing.
    pub(crate) unread: Unread,
    /// The lowest of them all.
    pub(crate) low: u32,
}

/// The next messages of `apart` to be settled, `None` after the last.
pub(crate) async fn next_again<S>(
    conn: &mut Connection<S>,
    apart: &mut Apart,
    detail: MessageDetail,
) -> ImapResult<Option<Piece>>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let Some(settled) = apart.next(conn, fetch_items(detail)).await? else {
        return Ok(None);
    };
    let low = settled.uids.first().copied().unwrap_or(1);
    let mut unread = reasons(settled.uids, &settled.refused);
    let mut rows = settled.rows;
    rows.retain(|row| row.is_message() && unread.remove(&row.uid).is_some());
    conn.settle_attachments(&mut rows, detail).await?;
    Ok(Some(Piece { rows, unread, low }))
}

/// Asks once more for the content of `missing`, the oldest first, apart where the server refuses
/// them together ([`crate::refused`]).
///
/// # Errors
///
/// Those of the commands, but for a refusal ([`Again::stopped`]).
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
    let mut apart = Apart::new(missing.clone(), per_set, Order::OldestFirst);
    loop {
        match next_again(conn, &mut apart, detail).await {
            Ok(None) => return Ok(again),
            Ok(Some(mut piece)) => {
                missing.retain(|uid| !piece.unread.contains_key(uid));
                for row in &piece.rows {
                    missing.remove(&row.uid);
                }
                again.rows.append(&mut piece.rows);
                again.unread.append(&mut piece.unread);
            }
            Err(refusal @ (ImapError::No(_) | ImapError::Bye(_) | ImapError::RateLimited(_))) => {
                again.stopped = missing.first().map(|&at| Stopped { at, refusal });
                return Ok(again);
            }
            Err(err) => return Err(err),
        }
    }
}

/// [`ask_again`] for the flags of messages already stored. One whose flags are refused for now is
/// not `unread`: the pass goes on to the content of what arrived and stops at `past`, the end of
/// that.
pub(crate) async fn ask_state_again<S>(
    conn: &mut Connection<S>,
    mut missing: BTreeSet<u32>,
    items: &str,
    past: u32,
) -> ImapResult<Again>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let mut again = Again::default();
    let per_set = conn.negotiated.within_message_limit(STRUCTURE_BATCH);
    let given = conn.uid_fetch_apart(&missing, items, per_set).await?;
    for row in given.rows {
        if missing.remove(&row.uid) {
            again.rows.push(row);
        }
    }
    missing.retain(|uid| !given.put_off.uids.contains(uid));
    again.stopped = given.put_off.refusal.map(|reply| Stopped {
        at: past,
        refusal: ImapError::No(reply),
    });
    again.unread = reasons(missing, &given.refused);
    Ok(again)
}

fn reasons(uids: BTreeSet<u32>, refused: &BTreeSet<u32>) -> Unread {
    let reason = |uid| {
        if refused.contains(&uid) {
            NotGivenReason::Refused
        } else {
            NotGivenReason::NoAnswer
        }
    };
    uids.into_iter().map(|uid| (uid, reason(uid))).collect()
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

/// The messages a pass has gone past, which gave nothing asked twice, until the chunk whose cursor
/// covers them goes out. One without content stays unstored, and one without flags keeps its state.
/// Neither is called gone, and neither stops the folder. No later delta asks for the content.
#[derive(Debug, Default)]
pub(crate) struct Ungiven(Mutex<Vec<NotGiven>>);

impl Ungiven {
    /// Notes those of `unread` that the server holds: all but the ones a whole listing shows to be
    /// gone.
    ///
    /// # Errors
    ///
    /// Those of the listing.
    pub(crate) async fn note_held<S>(
        &self,
        conn: &mut Connection<S>,
        mut unread: Unread,
        mailbox: &MailboxId,
        uid_validity: u32,
    ) -> ImapResult<()>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send,
    {
        let (Some((&lowest, _)), Some((&highest, _))) =
            (unread.first_key_value(), unread.last_key_value())
        else {
            return Ok(());
        };
        let search = DatedSearch {
            lowest: Some(lowest),
            highest: Some(highest),
            ..DatedSearch::default()
        };
        let listing = conn.list_counted(search, Effort::Light).await?;
        if listing.proof.is_some() {
            unread.retain(|uid, _| listing.uids.contains(uid));
        }
        self.note(unread, mailbox, uid_validity);
        Ok(())
    }

    /// Notes `unread`, held or gone, for a pass with no session left to ask on.
    pub(crate) fn note(&self, unread: Unread, mailbox: &MailboxId, uid_validity: u32) {
        let named = unread
            .into_iter()
            .map(|(uid, why)| NotGiven::new(message_key(mailbox.as_str(), uid_validity, uid), why));
        self.lock().extend(named);
    }

    /// `chunk`, naming what was noted since the one before.
    pub(crate) fn onto(&self, chunk: EmailChunk) -> EmailChunk {
        chunk.with_not_given(core::mem::take(&mut *self.lock()))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<NotGiven>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
