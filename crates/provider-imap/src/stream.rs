//! Streaming email sync — the incremental, resumable counterpart to [`crate::sync`].
//!
//! [`stream_email`] `SELECT`s the bound mailbox once and splits into two paths:
//!
//! - A **cold backfill** (a first sync, or one resuming below a prior watermark) is streamed here:
//!   it descends newest-UID-first, pulls each `UID FETCH` group **one row at a time**
//!   ([`Connection::next_fetch_row`]) so a chunk commits every `chunk_size` messages *within* one
//!   batched fetch (visible before the whole group downloads). The cursor's `backfill_low`
//!   watermark advances at each **fetch-batch group boundary**, so a kill resumes below the last
//!   completed group (re-fetching at most that group's rows, which re-upsert idempotently) — commit
//!   granularity is `chunk_size`; resume granularity is `fetch_batch` (`store-and-sync.md`). This
//!   is the responsive, resumable path a large mailbox needs. A pass that **starts fresh** (no
//!   prior watermark) sees the whole in-window set in one run, so its completing chunk
//!   **reconciles** against the accumulated present set — tombstoning local rows the server no
//!   longer has (the `reset`/`clear`/normalizer contract); a *resumed* pass completes additively
//!   (its present set is partial). Without QRESYNC the next pass reconciles; with it no later delta
//!   names what was expunged before the backfill began, so the last chunk is marked unproven.
//! - A **delta** (new arrivals, or a QRESYNC flag/expunge reconcile) or a **`UIDVALIDITY`-reset
//!   re-snapshot** is delegated to the battle-tested [`crate::sync::sync_page`] and re-chunked with
//!   [`split_page`]. These are small (a delta) or rare (a reset), so fetching a page whole before
//!   re-chunking is fine.
//!
//! Previews are **not** hydrated here (reading bodies would defeat fast metadata
//! streaming); a host fetches bodies on demand for the rows it shows.
//!
//! The returned stream borrows the connection mutably for its whole lifetime (the session is
//! stateful and sequential — one command at a time). The provider lends it one from the
//! account's pool for the pass (`crate::provider`), so concurrent passes run on separate
//! connections.

use std::sync::Arc;

use engine_core::{
    ids::{MailboxId, ProviderKey},
    mail::Message,
    sync::{SyncState, SyncWindow},
    time::CalendarDate,
};
use engine_provider::{
    EmailChunk, ListedAfter, MessageDetail, PassMode, ProviderError, ProviderResult, SyncKind,
    split_page,
};
use futures_util::Stream;
use time::Month;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::{
    cursor::MailboxCursor,
    mail::message_from_fetch,
    metadata_fetch::{fetch_items, needs_structure, settle_across, spare_helpers},
    parse::FetchRow,
    pool::ImapPool,
    sync::{effective_uid_next, sync_page_selected, uid_set_spec},
    transport::Connection,
    transport_command::format_imap_date,
};

/// Streams the bound mailbox's email for one pass. See the module docs.
#[allow(clippy::too_many_arguments)] // the listing inputs are all distinct
pub(crate) fn stream_email<'a, S>(
    conn: &'a mut Connection<S>,
    pool: Option<&'a Arc<ImapPool<S>>>,
    mailbox: &'a MailboxId,
    cursor: Option<&'a SyncState>,
    window: SyncWindow,
    fetch_batch: usize,
    chunk_size: usize,
    detail: MessageDetail,
) -> impl Stream<Item = ProviderResult<EmailChunk>> + Send + 'a
where
    S: AsyncRead + AsyncWrite + Unpin + Send + Sync + 'static,
{
    async_stream::try_stream! {
        let fetch_batch = conn.negotiated.within_message_limit(fetch_batch);
        let qresync = conn.qresync_enabled();
        let select = if qresync {
            conn.select_condstore(mailbox.as_str()).await?
        } else {
            conn.select(mailbox.as_str()).await?
        };
        let uid_validity = select.uid_validity;
        let uid_next = effective_uid_next(conn, &select).await?;
        let prior = cursor.and_then(MailboxCursor::current);
        let since = imap_since(window)?;

        // A cold backfill: a first sync (no cursor), or one resuming below a prior
        // watermark under the same UID space. Anything else — a delta, or a reset
        // (UIDVALIDITY changed) — goes through the tested page path below.
        let backfill = match prior {
            None => Some(uid_next.saturating_sub(1)),
            Some(p) if p.uid_validity == uid_validity => {
                p.backfill_low.map(|low| low.saturating_sub(1))
            }
            Some(_) => None,
        };

        if let Some(high) = backfill {
            // The frontier the checkpoint records: the UIDNEXT **and** HIGHESTMODSEQ
            // captured when the backfill first started (so mail that arrives, and flag/
            // expunge changes that happen, *during* the backfill are caught by the first
            // delta afterwards), preserved across resumes — the resumed SELECT's fresher
            // values would otherwise skip everything that changed since the kill.
            // A backfill that STARTS fresh this session (no prior watermark) sees the
            // whole in-window set in one run, so its completing chunk reconciles: it
            // tombstones local rows the server no longer has (the `reset`/`clear`/
            // normalizer contract). A *resumed* backfill only saw part of the set this
            // session, so it completes additively, with no tombstone (`Completion::end`).
            // Without QRESYNC the next pass reconciles, which its cursor therefore may not skip.
            let is_fresh = prior.is_none();
            let frontier = MailboxCursor {
                uid_validity,
                uid_next: prior.map_or(uid_next, |p| p.uid_next),
                highest_modseq: prior.and_then(|p| p.highest_modseq).or(select.highest_modseq),
                backfill_low: None,
                reconciled: is_fresh,
                version: crate::cursor::CURSOR_VERSION,
                band_low: None,
                // A cursor that was given and not continued is a lost one, unlike none.
                lost: prior.map_or(cursor.is_some(), |p| p.lost),
            };
            let (groups, windowed_total) =
                backfill_groups(conn, high, since.as_deref(), fetch_batch).await?;
            // The progress denominator: the in-window count when bounded, else the
            // mailbox's message count from SELECT.
            let total = windowed_total
                .or_else(|| Some(usize::try_from(select.exists).unwrap_or(usize::MAX)));
            let empty = groups.is_empty();
            let completion = Completion::Backfill { frontier, is_fresh };
            let scan = backfill_scan(
                conn,
                pool,
                mailbox,
                uid_validity,
                groups,
                completion,
                total,
                chunk_size,
                detail,
            );
            for await chunk in scan {
                yield within(chunk?, window);
            }
            // An empty mailbox has no group to carry the completing cursor, so mark it
            // here (the last group already advances to `frontier` when non-empty). A
            // fresh pass reconciles against the empty present set (tombstoning every
            // stale local row); a resume just completes.
            if empty {
                yield completion.end(Vec::new(), Vec::new(), total);
            }
            return;
        }

        // Delta or reset: drain the page primitive and re-chunk. The pass mode is
        // decided once — a snapshot (reset) reconciles/tombstones, a delta is additive.
        let mut page_token = None;
        let mut mode: Option<PassMode> = None;
        let mut total: Option<usize> = None;
        let final_cursor = loop {
            // Reuse the SELECT already done above — the mailbox stays selected across
            // the pass, so the page path must not re-SELECT.
            let page = sync_page_selected(
                conn,
                mailbox,
                &select,
                uid_next,
                cursor,
                page_token.as_ref(),
                fetch_batch,
                since.as_deref(),
                detail,
            )
            .await?;
            total = total.or(page.total);
            let pass_mode = *mode.get_or_insert(match page.kind {
                SyncKind::Snapshot => PassMode::Reconcile,
                SyncKind::Delta => PassMode::Additive,
            });
            let is_last = page.next_page.is_none();
            let next_cursor = page.next_cursor.clone();
            let chunks = split_page(
                pass_mode,
                page.changed,
                page.patched,
                page.removed,
                page.present,
                total,
                chunk_size,
            );
            for chunk in chunks {
                yield within(chunk, window);
            }
            if is_last {
                break next_cursor;
            }
            page_token = page.next_page;
        };
        // A band in progress rides through the delta on the same UID space (`crate::band`).
        let final_cursor = crate::band::carried(final_cursor, prior);
        let marker = match mode.unwrap_or(PassMode::Additive) {
            PassMode::Additive => {
                EmailChunk::additive(Vec::new(), Vec::new(), total, final_cursor)
            }
            PassMode::Reconcile => {
                EmailChunk::reconcile_last(Vec::new(), Vec::new(), total, final_cursor)
            }
        };
        yield marker;
    }
}

/// Streams the backfill's descending UID `groups` row by row, emitting an additive
/// chunk every `chunk_size` messages and checkpointing `backfill_low` = each group's
/// lowest UID at its boundary, so a crash resumes below it. `frontier` carries the
/// `UIDNEXT`/modseq the checkpoint records.
///
/// When `is_fresh` (the backfill started with no prior watermark), it accumulates the
/// server's full in-window key set as it goes and makes the **last** group's chunk a
/// [`reconcile_last`](EmailChunk::reconcile_last) carrying it, so the store tombstones
/// local rows the server no longer has. A resumed backfill (`is_fresh` false) saw only
/// part of the set this session, so it completes additively (no tombstone).
#[allow(clippy::too_many_arguments)] // the fetch inputs plus how the scan completes are all distinct
pub(crate) fn backfill_scan<'c, S>(
    conn: &'c mut Connection<S>,
    pool: Option<&'c Arc<ImapPool<S>>>,
    mailbox: &'c MailboxId,
    uid_validity: u32,
    groups: Vec<(String, u32)>,
    completion: Completion,
    total: Option<usize>,
    chunk_size: usize,
    detail: MessageDetail,
) -> impl Stream<Item = ProviderResult<EmailChunk>> + 'c
where
    S: AsyncRead + AsyncWrite + Unpin + Send + Sync + 'static,
{
    async_stream::try_stream! {
        let is_fresh = completion.reconciles();
        let last_index = groups.len().saturating_sub(1);
        // The full in-window key set, accumulated across groups for the fresh-pass
        // reconcile (left empty on a resume, which does not tombstone).
        let mut present: Vec<ProviderKey> = Vec::new();
        for (index, (spec, group_low)) in groups.into_iter().enumerate() {
            conn.uid_fetch_stream_start(&spec, fetch_items(detail)).await?;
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
                let (row, first_seen) = match conn.next_fetch_row().await? {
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
                if is_fresh && first_seen {
                    present.push(message.id.key().clone());
                }
                // A correction whose first copy has not gone out yet takes its place, so one chunk
                // never names a message twice.
                let held = if first_seen {
                    None
                } else {
                    buf.iter_mut().find(|held| held.id == message.id)
                };
                match held {
                    Some(held) => *held = message,
                    None => buf.push(message),
                }
                if chunk_size != 0 && buf.len() >= chunk_size {
                    // An intermediate chunk of this group: visible, cursor held.
                    yield EmailChunk::additive_held(core::mem::take(&mut buf), Vec::new(), total);
                }
            }
            let changed = core::mem::take(&mut buf);
            if index == last_index {
                // The completing chunk advances to the steady-state cursor and, for a fresh
                // pass, reconciles against the accumulated present set.
                yield completion.end(changed, core::mem::take(&mut present), total);
            } else {
                // An intermediate group checkpoints its lowest UID (the resume point).
                let checkpoint = completion.checkpoint(group_low);
                yield EmailChunk::additive(changed, Vec::new(), total, checkpoint);
            }
        }
    }
}

/// How a [`backfill_scan`] checkpoints its groups and what its last chunk advances to.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Completion {
    /// A cold backfill: each group checkpoints `backfill_low`, and the last advances to the
    /// `frontier`, reconciling when the pass started fresh.
    Backfill {
        /// The cursor the backfill completes on.
        frontier: MailboxCursor,
        /// Whether the pass saw the whole window this session, and so reconciles.
        is_fresh: bool,
    },
    /// A widening's band: each group checkpoints the band watermark, and the last advances to
    /// the delta cursor the band kept (`crate::band`).
    Band {
        /// The delta cursor, with no band in it.
        kept: MailboxCursor,
    },
}

impl Completion {
    fn reconciles(self) -> bool {
        matches!(self, Self::Backfill { is_fresh: true, .. })
    }

    fn checkpoint(self, low: u32) -> SyncState {
        match self {
            Self::Backfill { frontier, .. } => MailboxCursor {
                backfill_low: Some(low),
                reconciled: false,
                ..frontier
            },
            Self::Band { kept } => MailboxCursor {
                band_low: Some(low),
                ..kept
            },
        }
        .encode()
    }

    /// The chunk that ends the scan, `present` being every key it saw.
    ///
    /// A resumed backfill is the rest of a listing whose start an earlier pass read, so it cannot
    /// say which messages are gone. No later pass may either: a QRESYNC delta tells what vanished
    /// since the backfill began, not what was gone by then.
    fn end(
        self,
        changed: Vec<Message>,
        present: Vec<ProviderKey>,
        total: Option<usize>,
    ) -> EmailChunk {
        let additive = |changed, cursor: MailboxCursor| {
            EmailChunk::additive(changed, Vec::new(), total, cursor.encode())
        };
        match self {
            Self::Backfill { frontier, is_fresh } => {
                let last = MailboxCursor {
                    lost: false,
                    ..frontier
                };
                if is_fresh {
                    return EmailChunk::reconcile_last(changed, present, total, last.encode());
                }
                additive(changed, last).with_unproven(if frontier.lost {
                    ListedAfter::LostCheckpoint
                } else {
                    ListedAfter::NoCheckpoint
                })
            }
            Self::Band { kept } => additive(changed, kept),
        }
    }
}

/// The descending UID groups a backfill fetches: the sync-depth window's UIDs (via
/// `UID SEARCH SINCE`) when bounded, else the full `1..=high` range chunked by
/// `fetch_batch`. Each entry is `(compact set spec, lowest UID)`, newest group first.
async fn backfill_groups<S>(
    conn: &mut Connection<S>,
    high: u32,
    since: Option<&str>,
    fetch_batch: usize,
) -> ProviderResult<(Vec<(String, u32)>, Option<usize>)>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    if high == 0 {
        return Ok((Vec::new(), since.map(|_| 0)));
    }
    match since {
        Some(date) => {
            let mut uids: Vec<u32> = conn
                .uid_search_since(date)
                .await?
                .into_iter()
                .filter(|&uid| uid <= high)
                .collect();
            uids.sort_unstable_by(|a, b| b.cmp(a)); // descending
            let total = uids.len();
            Ok((list_groups(&uids, fetch_batch), Some(total)))
        }
        // A full range's exact count (over UID gaps) is unknown here; the caller
        // supplies the mailbox's message count from SELECT as the denominator.
        None => Ok((full_range_groups(high, 1, fetch_batch), None)),
    }
}

/// Descending contiguous UID ranges of `fetch_batch` width covering `[low_floor, high]`.
fn full_range_groups(high: u32, low_floor: u32, fetch_batch: usize) -> Vec<(String, u32)> {
    if high < low_floor {
        return Vec::new();
    }
    let step = if fetch_batch == 0 {
        high - low_floor + 1
    } else {
        u32::try_from(fetch_batch).unwrap_or(u32::MAX)
    };
    let mut groups = Vec::new();
    let mut window_high = high;
    loop {
        let window_low = low_floor.max(window_high.saturating_sub(step.saturating_sub(1)));
        groups.push((format!("{window_low}:{window_high}"), window_low));
        if window_low == low_floor {
            break;
        }
        window_high = window_low - 1;
    }
    groups
}

/// Groups a descending UID list into compact set specs of `fetch_batch` UIDs each.
pub(crate) fn list_groups(uids_desc: &[u32], fetch_batch: usize) -> Vec<(String, u32)> {
    let step = if fetch_batch == 0 {
        uids_desc.len().max(1)
    } else {
        fetch_batch
    };
    uids_desc
        .chunks(step)
        .map(|chunk| {
            let mut sorted = chunk.to_vec();
            sorted.sort_unstable();
            let low = *sorted.first().expect("chunks() yields no empty slice");
            (uid_set_spec(&sorted), low)
        })
        .collect()
}

/// The IMAP `dd-Mon-yyyy` floor for a sync-depth window, or `None` for the full
/// history.
///
/// It names the day **before** the floor. `SINCE` compares the server's day of a message's
/// `INTERNALDATE`, which can be a day off the UTC day the engine judges by: on a server behind UTC,
/// a message the engine dates on the floor is the server's day before. The extra day is dropped by
/// the window as the chunks go out ([`within`], and the caller's filter on additive chunks).
pub(crate) fn imap_since(window: SyncWindow) -> ProviderResult<Option<String>> {
    window
        .floor()
        .map(|floor| imap_date(floor.checked_add_days(-1).unwrap_or(floor)))
        .transpose()
}

/// `chunk` with the whole messages `window` does not admit taken out of a reconcile, their keys
/// left present: what the day searched past the floor adds is enumerated, so nothing held is
/// tombstoned for it, and not stored. An additive chunk is the caller's to judge (`into_update`).
fn within(mut chunk: EmailChunk, window: SyncWindow) -> EmailChunk {
    if chunk.mode == PassMode::Reconcile && window.is_bounded() {
        chunk
            .changed
            .retain(|message| window.admits(message.received_at.or(message.sent_at)));
    }
    chunk
}

/// A calendar date as an IMAP search names it, `dd-Mon-yyyy`.
pub(crate) fn imap_date(date: CalendarDate) -> ProviderResult<String> {
    let month = Month::try_from(date.month())
        .map_err(|_| ProviderError::invalid_state("sync window has an invalid month"))?;
    let date = time::Date::from_calendar_date(date.year(), month, date.day())
        .map_err(|_| ProviderError::invalid_state("sync window is not a real date"))?;
    Ok(format_imap_date(date))
}

#[cfg(test)]
#[path = "stream_tests.rs"]
mod tests;
