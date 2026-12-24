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
    mail::message_from_fetch,
    metadata_fetch::{fetch_items, needs_structure, settle_across, spare_helpers},
    parse::FetchRow,
    pool::ImapPool,
    stream_completion::Completion,
    stream_groups::Group,
    transport::Connection,
    unanswered::{Held, Unread, ask_again, keys_of},
};

/// Streams the backfill's descending UID `groups` row by row, emitting an additive
/// chunk every `chunk_size` messages and checkpointing `backfill_low` = each group's
/// lowest UID at its boundary, so a crash resumes below it. The checkpoint's `UIDNEXT` and modseq
/// are `completion`'s.
///
/// A message of a group that `held` names and that gave no content is asked for again before the
/// group's checkpoint, and `unread` hears of it if it still gives none ([`crate::unanswered`]). So
/// is what a server that refuses the group for one message did not give ([`crate::refused`]).
///
/// When the backfill started with no prior watermark, the **last** group's chunk carries every
/// message the folder holds ([`Held::present`]), so the store tombstones local rows the server no
/// longer has. A resumed backfill saw only part of the set this session, so it completes additively
/// (no tombstone).
#[allow(clippy::too_many_arguments)] // the fetch inputs plus how the scan completes are all distinct
pub(crate) fn backfill_scan<'c, S>(
    conn: &'c mut Connection<S>,
    pool: Option<&'c Arc<ImapPool<S>>>,
    mailbox: &'c MailboxId,
    uid_validity: u32,
    groups: Vec<Group>,
    mut held: Held,
    completion: Completion,
    total: Option<usize>,
    chunk_size: usize,
    detail: MessageDetail,
    unread: Unread<'c>,
) -> impl Stream<Item = ProviderResult<EmailChunk>> + 'c
where
    S: AsyncRead + AsyncWrite + Unpin + Send + Sync + 'static,
{
    async_stream::try_stream! {
        let is_full = |buf: &[Message]| chunk_size != 0 && buf.len() >= chunk_size;
        let last_index = groups.len().saturating_sub(1);
        // Every message whose content came.
        let mut read: BTreeSet<u32> = BTreeSet::new();
        // The UID the groups so far reach down to, and the lowest above it nobody can account for.
        let mut reached = completion.extent();
        let mut untold: Option<u32> = None;
        for (index, group) in groups.into_iter().enumerate() {
            conn.uid_fetch_stream_start(&group.spec, fetch_items(detail)).await?;
            let mut buf: Vec<Message> = Vec::new();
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
            loop {
                let next = match conn.next_fetch_row().await {
                    // What the group did not give is asked for apart below.
                    Err(refusal) if conn.goes_on_after(&refusal).await? => None,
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
                    conn.lent.answered(row.uid);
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
                if is_full(&buf) {
                    // An intermediate chunk of this group: visible, cursor held.
                    yield EmailChunk::additive_held(core::mem::take(&mut buf), Vec::new(), total);
                }
            }
            let missing = held.unanswered(conn, &group, &read).await?;
            if !missing.is_empty() {
                let again = ask_again(conn, missing, detail).await?;
                for row in &again.rows {
                    read.insert(row.uid);
                    buf.push(message_from_fetch(row, mailbox, uid_validity));
                    if is_full(&buf) {
                        yield EmailChunk::additive_held(
                            core::mem::take(&mut buf),
                            Vec::new(),
                            total,
                        );
                    }
                }
                if !again.unread.is_empty() {
                    if !buf.is_empty() {
                        yield EmailChunk::additive_held(
                            core::mem::take(&mut buf),
                            Vec::new(),
                            total,
                        );
                    }
                    unread
                        .report(conn, &again.unread, mailbox, uid_validity)
                        .await?;
                }
            }
            let low = if index == last_index { 1 } else { group.low };
            untold = held.untold(&read, low, reached).or(untold);
            reached = group.low;
            if index == last_index {
                // The completing chunk advances to the steady-state cursor and, for a fresh
                // pass, reconciles against everything the folder holds.
                let listed = if completion.reconciles() {
                    let listed = held.present(conn, core::mem::take(&mut read)).await?;
                    Some((keys_of(listed.uids, mailbox, uid_validity), listed.proof))
                } else {
                    None
                };
                yield completion.end(buf, listed, untold, total);
            } else {
                // An intermediate group checkpoints its lowest UID (the resume point).
                let checkpoint = completion.checkpoint(group.low, untold);
                yield EmailChunk::additive(buf, Vec::new(), total, checkpoint);
            }
        }
    }
}
