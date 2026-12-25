//! The fetching half of a streamed scan: a folder's groups, newest first, row by row.
//!
//! Split from [`crate::stream`], which decides what a pass reads, since a widening's band
//! ([`crate::band`]) is fetched the same way.

use std::{collections::BTreeSet, sync::Arc};

use engine_core::{ids::MailboxId, mail::Message};
use engine_provider::{EmailChunk, MessageDetail, ProviderResult};
use futures_util::Stream;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::{
    error::ImapError,
    mail::message_from_fetch,
    metadata_fetch::{fetch_items, needs_structure, settle_across, spare_helpers},
    parse::FetchRow,
    pool::ImapPool,
    stream_completion::Completion,
    stream_groups::Group,
    transport::Connection,
    transport_search::DatedSearch,
    whole::{Extent, Listing},
    withheld::keys_of,
};

/// What a scan reads of a folder.
#[derive(Debug)]
pub(crate) struct Scan<'s> {
    /// Its parts, newest first.
    pub(crate) groups: Vec<Group>,
    /// The highest UID in them.
    pub(crate) high: u32,
    /// The messages asked for, and the listing the groups were made from, for a scan of part of
    /// the folder.
    pub(crate) search: DatedSearch<'s>,
    pub(crate) listing: Option<Listing>,
    /// What the folder stated before.
    pub(crate) before: Extent,
    /// The progress denominator.
    pub(crate) total: Option<usize>,
}

/// Streams the descending UID groups of `scan` row by row, emitting an additive chunk every
/// `chunk_size` messages and checkpointing each group's lowest UID at its boundary, so a crash
/// resumes below it. The checkpoint's `UIDNEXT` and modseq are `completion`'s.
///
/// The last chunk comes after what the folder holds was compared with what was read
/// ([`crate::withheld`]). For a backfill that started with no prior watermark it carries every
/// message the folder holds, so the store tombstones local rows the server no longer has.
#[allow(clippy::too_many_arguments)] // the fetch inputs plus how the scan completes are all distinct
pub(crate) fn backfill_scan<'c, S>(
    conn: &'c mut Connection<S>,
    pool: Option<&'c Arc<ImapPool<S>>>,
    mailbox: &'c MailboxId,
    uid_validity: u32,
    scan: Scan<'c>,
    completion: Completion,
    chunk_size: usize,
    detail: MessageDetail,
) -> impl Stream<Item = ProviderResult<EmailChunk>> + 'c
where
    S: AsyncRead + AsyncWrite + Unpin + Send + Sync + 'static,
{
    async_stream::try_stream! {
        let Scan { groups, high, search, listing, before, total } = scan;
        let last_index = groups.len().saturating_sub(1);
        // Every message whose content came.
        let mut read: BTreeSet<u32> = BTreeSet::new();
        let mut buf: Vec<Message> = Vec::new();
        for (index, group) in groups.into_iter().enumerate() {
            conn.uid_fetch_stream_start(&group.spec, fetch_items(detail)).await?;
            // A row goes out as its headers arrive, so the list fills before the structure fetch
            // below has run: on Yahoo most mail is multipart and that fetch takes seconds a
            // group. One the headers left the attachment flag open for goes out as having none,
            // which is how an open row reads, and a copy waits for the group's metadata to end;
            // those are then settled at once over this connection and any spare ones
            // (`crate::metadata_fetch`), and only a row whose structure shows an attachment goes
            // out again, before the group's checkpoint.
            let mut open: Vec<FetchRow> = Vec::new();
            let mut corrected: Vec<FetchRow> = Vec::new();
            let mut settled = false;
            let mut refusal = None;
            loop {
                let next = match conn.next_fetch_row().await {
                    // What the group did not give is asked for below.
                    Err(ImapError::No(reply)) => {
                        refusal = Some(reply);
                        None
                    }
                    next => next?,
                };
                let (row, first_seen) = match next {
                    // A flag change the server interleaved, which the delta from this backfill's
                    // start reports, or a message whose content did not come. Neither is stored
                    // as a message.
                    Some(row) if !row.is_message() => continue,
                    Some(row) => {
                        if needs_structure(&row, detail) {
                            open.push(row.clone());
                        }
                        (row, true)
                    }
                    None if !settled && !open.is_empty() => {
                        let helpers =
                            spare_helpers(pool, mailbox.as_str(), uid_validity, open.len()).await;
                        corrected = settle_across(conn, helpers, &mut open).await?;
                        corrected.retain(|row| row.has_attachment == Some(true));
                        settled = true;
                        continue;
                    }
                    None => match corrected.pop() {
                        Some(row) => (row, false),
                        None => break,
                    },
                };
                let message = message_from_fetch(&row, mailbox, uid_validity);
                if first_seen {
                    read.insert(row.uid);
                }
                // A correction whose first copy has not gone out yet takes its place, so one chunk
                // never names a message twice.
                let waiting = if first_seen {
                    None
                } else {
                    buf.iter_mut().find(|waiting| waiting.id == message.id)
                };
                match waiting {
                    Some(waiting) => *waiting = message,
                    None => buf.push(message),
                }
                if chunk_size != 0 && buf.len() >= chunk_size {
                    // An intermediate chunk of this group: visible, cursor held.
                    yield EmailChunk::additive_held(core::mem::take(&mut buf), Vec::new(), total);
                }
            }
            if let Some(refusal) = refusal {
                let items = fetch_items(detail);
                let mut rows = conn.uid_fetch_rest(&group.spec, items, &read, refusal).await?;
                rows.retain(FetchRow::is_message);
                conn.settle_attachments(&mut rows, detail).await?;
                read.extend(rows.iter().map(|row| row.uid));
                buf.extend(rows.iter().map(|row| message_from_fetch(row, mailbox, uid_validity)));
            }
            if index != last_index {
                // An intermediate group checkpoints its lowest UID (the resume point).
                let checkpoint = completion.checkpoint(group.low);
                let found = core::mem::take(&mut buf);
                yield EmailChunk::additive(found, Vec::new(), total, checkpoint);
            }
        }
        let mut held = conn.held(search, listing, before, &read).await?;
        let missing = held.uids.range(..=high).filter(|uid| !read.contains(uid)).copied();
        let missing: BTreeSet<u32> = missing.collect();
        let again = conn.ask_again(missing, &read, mailbox, uid_validity, detail).await?;
        buf.extend(again.iter().map(|row| message_from_fetch(row, mailbox, uid_validity)));
        held.uids.append(&mut read);
        let proof = held.proof.filter(|_| conn.withheld.is_empty());
        let present = keys_of(held.uids, mailbox, uid_validity);
        yield completion.end(buf, present, proof, total);
    }
}
