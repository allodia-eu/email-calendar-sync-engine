//! Streaming email sync — the incremental, resumable counterpart to [`crate::sync`].
//!
//! [`stream_email`] `SELECT`s the bound mailbox once and splits into two paths:
//!
//! - A **cold backfill** (a first sync, one that replaces a cursor nothing can continue such as a
//!   renumbered folder's, or one resuming below a prior watermark) is streamed here: it descends
//!   newest-UID-first, pulls each `UID FETCH` group **one row at a time**
//!   ([`Connection::next_fetch_row`]) so a chunk commits every `chunk_size` messages *within* one
//!   batched fetch (visible before the whole group downloads). The cursor's `backfill_low`
//!   watermark advances at each **fetch-batch group boundary**, so a kill resumes below the last
//!   completed group (re-fetching at most that group's rows, which re-upsert idempotently) — commit
//!   granularity is `chunk_size`; resume granularity is `fetch_batch` (`store-and-sync.md`). This
//!   is the responsive, resumable path a large mailbox needs. A pass that **starts fresh** (no
//!   prior watermark) sees the whole in-window set in one run, so its completing chunk
//!   **reconciles** against the accumulated present set — tombstoning local rows the server no
//!   longer has (the `reset`/`clear`/normalizer contract); a *resumed* pass completes additively
//!   (its present set is partial), its last chunk marked unproven, and the next pass reconciles. So
//!   does any pass whose server did not say which messages it holds
//!   ([`Listing::whole`](crate::transport_search::Listing::whole)).
//! - A **delta** is [`crate::sync::delta`]'s, re-chunked with [`split_page`]. It is small, so
//!   fetching it whole before re-chunking is fine.
//!
//! Previews are **not** hydrated here (reading bodies would defeat fast metadata
//! streaming); a host fetches bodies on demand for the rows it shows.
//!
//! The returned stream borrows the connection mutably for its whole lifetime (the session is
//! stateful and sequential — one command at a time). The provider lends it one from the
//! account's pool for the pass (`crate::provider`), so concurrent passes run on separate
//! connections.

use std::{collections::BTreeSet, sync::Arc};

use engine_core::{
    ids::MailboxId,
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
    parse::{FetchRow, SelectData},
    pool::ImapPool,
    stream_completion::Completion,
    stream_groups::{Group, full_range_groups, list_groups},
    sync::delta,
    transport::Connection,
    transport_command::format_imap_date,
    unanswered::{Held, Unread, ask_again, keys_of},
};

/// Streams the bound mailbox's email for one pass, which `unread` tells what to do about a message
/// the server holds and does not give. See the module docs.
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
    unread: Unread<'a>,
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
        let uid_next = conn.open_uid_next().await?;
        let prior = cursor
            .and_then(MailboxCursor::current)
            .and_then(|prior| continued(prior, &select, qresync));
        let since = imap_since(window)?;

        // A cold backfill: a first sync, one that replaces a cursor nothing can continue, or one
        // resuming below a prior watermark. Anything else is a delta.
        let backfill = match prior {
            None => Some(uid_next.saturating_sub(1)),
            Some(p) => p.backfill_low.map(|low| low.min(uid_next).saturating_sub(1)),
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
            // The next pass reconciles, which its cursor, not `reconciled`, therefore asks for.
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
            let (groups, mut held) =
                backfill_groups(conn, high, is_fresh, since.as_deref(), fetch_batch).await?;
            if let Held::Listed(listing) = &held {
                unread.goes_on_after(listing)?;
            }
            // The progress denominator: the in-window count when bounded, else the
            // mailbox's message count from SELECT.
            let total = match &held {
                Held::Listed(listing) => Some(listing.uids.range(..=high).count()),
                Held::UpTo { .. } => select.exists.and_then(|n| usize::try_from(n).ok()),
            };
            let completion = Completion::Backfill { frontier, is_fresh };
            // An empty window or mailbox has no group to carry the completing cursor. A fresh
            // pass reconciles against what is listed (tombstoning every other local row); a
            // resume just completes.
            if groups.is_empty() {
                let present = match &mut held {
                    Held::Listed(listing) => {
                        listing.whole.then(|| core::mem::take(&mut listing.uids))
                    }
                    Held::UpTo { .. } => Some(BTreeSet::new()),
                };
                let present = present.map(|uids| keys_of(uids, mailbox, uid_validity));
                yield completion.end(Vec::new(), present, total);
                return;
            }
            let scan = backfill_scan(
                conn,
                pool,
                mailbox,
                uid_validity,
                groups,
                held,
                completion,
                total,
                chunk_size,
                detail,
                unread,
            );
            for await chunk in scan {
                yield within(chunk?, window);
            }
            return;
        }
        let Some(prior) = prior else { return };

        // The mailbox stays selected across the pass, so the delta must not SELECT again.
        let delta = delta(
            conn,
            mailbox,
            &select,
            uid_next,
            prior,
            fetch_batch,
            since.as_deref(),
            detail,
        )
        .await?;
        if delta.short {
            unread.short_of_a_list()?;
        }
        let mode = match delta.kind {
            SyncKind::Snapshot => PassMode::Reconcile,
            SyncKind::Delta => PassMode::Additive,
        };
        let chunks = split_page(
            mode,
            delta.changed,
            delta.patched,
            delta.removed,
            keys_of(delta.present, mailbox, uid_validity),
            delta.total,
            chunk_size,
        );
        for chunk in chunks {
            yield within(chunk, window);
        }
        unread
            .report(conn, &delta.unread, mailbox, uid_validity)
            .await?;
        // A band in progress rides through the delta on the same UID space (`crate::band`).
        let next = crate::band::carried(delta.next_cursor, Some(prior));
        if delta.short {
            yield EmailChunk::additive(Vec::new(), Vec::new(), delta.total, unreconciled(next))
                .with_unproven(ListedAfter::LostCheckpoint);
            return;
        }
        yield match mode {
            PassMode::Additive => {
                EmailChunk::additive(Vec::new(), Vec::new(), delta.total, next)
            }
            PassMode::Reconcile => {
                EmailChunk::reconcile_last(Vec::new(), Vec::new(), delta.total, next)
            }
        };
    }
}

/// `prior` where the folder can be read on from it, and `None` where it counts as lost: the folder
/// is then backfilled afresh, checkpoint by checkpoint, and reconciled.
///
/// - **Another `UIDVALIDITY`** voids every key.
/// - **No `HIGHESTMODSEQ`, on a session that has QRESYNC now.** There is nothing to ask
///   `CHANGEDSINCE` from, and a delta that recorded the current value would hide for good what
///   changed before it. A backfill in progress records its own baseline and goes on.
/// - **A stated `UIDNEXT` below the cursor's** may hand out a UID a second time (a mailbox restored
///   from a backup), and then a held key names another message. A server that computes `UIDNEXT`
///   from its highest UID does the same whenever the newest message goes, reusing nothing, and no
///   answer tells the two apart. A `UIDNEXT` this client derived says nothing, and `select` has the
///   server's own.
///
/// A backfill in progress keeps what it read when `UIDNEXT` goes back, or a folder whose newest
/// messages come and go would start over at each pass and never end. It goes on from the lower
/// `UIDNEXT`, so a UID handed out again is fetched again by the delta after it, and that delta
/// lists the folder. Where `HIGHESTMODSEQ` went back too the mailbox was restored, and mail
/// expunged since the backup may be back among the parts already read, so that one starts over.
fn continued(prior: MailboxCursor, select: &SelectData, qresync: bool) -> Option<MailboxCursor> {
    if prior.uid_validity != select.uid_validity {
        return None;
    }
    let backfilling = prior.backfill_low.is_some();
    if qresync && select.highest_modseq.is_some() && prior.highest_modseq.is_none() && !backfilling
    {
        return None;
    }
    match select
        .uid_next
        .filter(|&uid_next| uid_next < prior.uid_next)
    {
        None => Some(prior),
        Some(uid_next) => {
            let restored = matches!(
                (select.highest_modseq, prior.highest_modseq),
                (Some(now), Some(then)) if now < then
            );
            (backfilling && !restored).then_some(MailboxCursor { uid_next, ..prior })
        }
    }
}

/// Streams the backfill's descending UID `groups` row by row, emitting an additive
/// chunk every `chunk_size` messages and checkpointing `backfill_low` = each group's
/// lowest UID at its boundary, so a crash resumes below it. The checkpoint's `UIDNEXT` and modseq
/// are `completion`'s.
///
/// A message of a group that `held` names and that gave no content is asked for again before the
/// group's checkpoint, and `unread` hears of it if it still gives none ([`crate::unanswered`]).
///
/// When the backfill started with no prior watermark, the **last** group's chunk is a
/// [`reconcile_last`](EmailChunk::reconcile_last) carrying every message the folder holds
/// ([`Held::present`]), so the store tombstones local rows the server no longer has. A resumed
/// backfill saw only part of the set this session, so it completes additively (no tombstone).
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
                let (row, first_seen) = match conn.next_fetch_row().await? {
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
                if is_full(&buf) {
                    // An intermediate chunk of this group: visible, cursor held.
                    yield EmailChunk::additive_held(core::mem::take(&mut buf), Vec::new(), total);
                }
            }
            let missing = held.unanswered(conn, &group, &read, unread).await?;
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
            if index == last_index {
                // The completing chunk advances to the steady-state cursor and, for a fresh
                // pass, reconciles against everything the folder holds.
                let present = if completion.reconciles() {
                    held.present(conn, core::mem::take(&mut read), unread).await?
                } else {
                    None
                };
                let present = present.map(|uids| keys_of(uids, mailbox, uid_validity));
                yield completion.end(buf, present, total);
            } else {
                // An intermediate group checkpoints its lowest UID (the resume point).
                let checkpoint = completion.checkpoint(group.low);
                yield EmailChunk::additive(buf, Vec::new(), total, checkpoint);
            }
        }
    }
}

/// The descending UID groups a backfill of everything up to `high` fetches, and the messages it
/// should find there: the sync-depth window's (via `UID SEARCH SINCE`) when bounded, else the full
/// `1..=high` range chunked by `fetch_batch`.
async fn backfill_groups<S>(
    conn: &mut Connection<S>,
    high: u32,
    is_fresh: bool,
    since: Option<&str>,
    fetch_batch: usize,
) -> ProviderResult<(Vec<Group>, Held)>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let Some(date) = since.filter(|_| high > 0) else {
        let held = Held::UpTo {
            highest: high,
            whole: is_fresh,
        };
        return Ok((full_range_groups(high, fetch_batch), held));
    };
    let listed = conn.uid_search_since(date).await?;
    let descending: Vec<u32> = listed.uids.range(..=high).rev().copied().collect();
    Ok((list_groups(&descending, fetch_batch), Held::Listed(listed)))
}

/// `next` for a delta that could not tell which messages the folder holds, so that the pass after
/// it lists the folder ([`MailboxCursor::reconciled`]).
fn unreconciled(next: SyncState) -> SyncState {
    match MailboxCursor::decode(&next) {
        Some(cursor) => MailboxCursor {
            reconciled: false,
            ..cursor
        }
        .encode(),
        None => next,
    }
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
            .retain(|message| window.admits(message.received_at));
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
