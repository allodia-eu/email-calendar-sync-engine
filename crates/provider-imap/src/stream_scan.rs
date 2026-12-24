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
    metadata_fetch::{STRUCTURE_BATCH, fetch_items, needs_structure, settle_across, spare_helpers},
    parse::FetchRow,
    pool::ImapPool,
    refused::{Apart, Order},
    stream_completion::Completion,
    stream_groups::Group,
    transport::Connection,
    unanswered::{Held, Unread, keys_of, next_again},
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
    mut held: Held<'c>,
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
        let mut scanned = Scanned::default();
        // The UID the groups so far reach down to.
        let mut reached = completion.extent();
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
                    scanned.read.insert(row.uid);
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
            let missing = held.unanswered(conn, &group, &scanned.read).await?;
            let per_set = conn.negotiated.within_message_limit(STRUCTURE_BATCH);
            let mut apart = Apart::new(missing, per_set, Order::NewestFirst);
            while let Some(piece) = next_again(conn, &mut apart, detail).await? {
                for row in &piece.rows {
                    scanned.read.insert(row.uid);
                    buf.push(message_from_fetch(row, mailbox, uid_validity));
                    if is_full(&buf) {
                        yield EmailChunk::additive_held(
                            core::mem::take(&mut buf),
                            Vec::new(),
                            total,
                        );
                    }
                }
                if !piece.unread.is_empty() {
                    if !buf.is_empty() {
                        yield EmailChunk::additive_held(
                            core::mem::take(&mut buf),
                            Vec::new(),
                            total,
                        );
                    }
                    unread
                        .report(conn, &piece.unread, mailbox, uid_validity)
                        .await?;
                    scanned.passed.extend(piece.unread);
                }
                if conn.lent.has_redialled() && !apart.is_done() {
                    // This pass may run out of sessions before the group ends. The next one goes on
                    // from here.
                    let untold = held.untold(&scanned.read, piece.low, reached);
                    scanned.untold = untold.or(scanned.untold);
                    reached = piece.low;
                    let checkpoint = completion.checkpoint(piece.low, scanned.untold);
                    yield EmailChunk::additive(
                        core::mem::take(&mut buf),
                        Vec::new(),
                        total,
                        checkpoint,
                    );
                }
            }
            let low = if index == last_index { 1 } else { group.low };
            scanned.untold = held.untold(&scanned.read, low, reached).or(scanned.untold);
            reached = group.low;
            if index == last_index {
                scanned.changed = buf;
                let last = last_chunk(
                    conn,
                    held,
                    scanned,
                    completion,
                    total,
                    detail,
                    mailbox,
                    uid_validity,
                    unread,
                );
                yield Box::pin(last).await?;
                return;
            }
            // An intermediate group checkpoints its lowest UID (the resume point).
            let checkpoint = completion.checkpoint(group.low, scanned.untold);
            yield EmailChunk::additive(buf, Vec::new(), total, checkpoint);
        }
    }
}

/// What a scan's groups found.
#[derive(Debug, Default)]
pub(crate) struct Scanned {
    /// The messages of the last group that have not gone out.
    changed: Vec<Message>,
    /// Every message whose content came.
    read: BTreeSet<u32>,
    /// Those that gave none twice.
    passed: BTreeSet<u32>,
    /// The lowest UID nobody can account for.
    untold: Option<u32>,
}

/// The chunk that ends a scan. A listing that came short is taken once more first
/// ([`Held::list_again`]). It advances to the steady-state cursor and, for a fresh pass, reconciles
/// against everything the folder holds.
#[allow(clippy::too_many_arguments)] // how the scan completes, and what a fetch needs
pub(crate) async fn last_chunk<S>(
    conn: &mut Connection<S>,
    mut held: Held<'_>,
    scanned: Scanned,
    completion: Completion,
    total: Option<usize>,
    detail: MessageDetail,
    mailbox: &MailboxId,
    uid_validity: u32,
    unread: Unread<'_>,
) -> ProviderResult<EmailChunk>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let Scanned {
        mut changed,
        mut read,
        passed,
        ..
    } = scanned;
    let highest = completion.extent().saturating_sub(1);
    let again = held
        .list_again(conn, &(&read | &passed), highest, detail)
        .await?;
    for row in &again.rows {
        read.insert(row.uid);
        changed.push(message_from_fetch(row, mailbox, uid_validity));
    }
    unread
        .report(conn, &again.unread, mailbox, uid_validity)
        .await?;
    let listed = if completion.reconciles() {
        let listed = held.present(conn, read).await?;
        Some((keys_of(listed.uids, mailbox, uid_validity), listed.proof))
    } else {
        None
    };
    let untold = scanned.untold.filter(|_| held.is_short());
    Ok(completion
        .told(held.is_short())
        .end(changed, listed, untold, total))
}
