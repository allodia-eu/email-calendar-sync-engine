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
//!   (its present set is partial), its last chunk marked unproven, and the next pass reconciles.
//! - A **delta** is [`crate::sync::delta`]'s, re-chunked with [`split_page`]. It is small, so
//!   fetching it whole before re-chunking is fine.
//!
//! A pass **removes only with a proof** that it knows every message the folder holds
//! ([`crate::whole`]). One that ends without it leaves a cursor that has the next pass list the
//! folder before anything else. Where that listing has its proof, and the pass before may have
//! missed a message ([`MailboxCursor::lost`]), the folder is backfilled again: a message only
//! listed would count as present and never be fetched.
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
    sync::{SyncState, SyncWindow},
    time::CalendarDate,
};
use engine_provider::{
    EmailChunk, ListedAfter, MessageDetail, PassMode, ProviderError, ProviderResult, split_page,
};
use futures_util::Stream;
use time::Month;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::{
    cursor::MailboxCursor,
    parse::SelectData,
    pool::ImapPool,
    resync::quiet,
    stream_completion::Completion,
    stream_groups::{Group, full_range_groups, list_groups},
    stream_scan::{Scanned, backfill_scan, last_chunk},
    sync::{End, delta},
    transport::Connection,
    transport_command::format_imap_date,
    transport_search::DatedSearch,
    unanswered::{Held, Stopped, Ungiven, keys_of},
    whole::{Effort, Listing},
};

/// Streams the bound mailbox's email for one pass. A message the server holds and does not give is
/// named on the chunk that moves past it ([`EmailChunk::not_given`]). See the module docs.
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
        let ungiven = Ungiven::default();
        let fetch_batch = conn.negotiated.within_message_limit(fetch_batch);
        let qresync = conn.qresync_enabled();
        let select = if qresync {
            conn.select_condstore(mailbox.as_str()).await?
        } else {
            conn.select(mailbox.as_str()).await?
        };
        let uid_validity = select.uid_validity;
        let known_next = conn.known_uid_next().await?;
        let mut prior = cursor
            .and_then(MailboxCursor::current)
            .and_then(|prior| continued(prior, &select, qresync));
        // Where the folder does not say how far it goes, nothing past the cursor is known.
        let uid_next = known_next.unwrap_or_else(|| prior.map_or(1, |prior| prior.uid_next));
        let since = imap_since(window)?;
        let search = DatedSearch {
            since: since.as_deref(),
            ..DatedSearch::default()
        };

        // The pass before could not tell which messages the folder holds. Where it may have missed
        // one, or nothing has changed since, this one lists the folder before anything else, and
        // goes by what that shows. A delta lists it otherwise, and one from an older sync's cursor
        // always does: no pass before it has.
        let mut listing = None;
        let unproven = prior.filter(|prior| prior.backfill_low.is_none() && !prior.reconciled);
        let quiet = unproven.is_some_and(|from| {
            let modseq = select.highest_modseq;
            !from.is_uncounted() && quiet(&conn.negotiated, qresync, &from, uid_next, modseq)
        });
        if let Some(from) = unproven.filter(|from| from.lost || quiet) {
            let effort = if quiet { Effort::Light } else { Effort::Full };
            let listed = conn.list_counted(search, effort).await?;
            if listed.proof.is_none() && quiet {
                // Nothing has changed since it was read, and it still cannot be counted.
                yield EmailChunk::additive(Vec::new(), Vec::new(), None, from.encode())
                    .with_unproven(ListedAfter::LostCheckpoint);
                return;
            }
            if listed.proof.is_some() && from.lost {
                // A message it names may be one no pass was told of, so each is fetched.
                prior = None;
            }
            listing = Some(listed);
        }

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
                reconciled: false,
                version: crate::cursor::CURSOR_VERSION,
                band_low: None,
                // A cursor that was given and not continued is a lost one, unlike none.
                lost: prior.map_or(cursor.is_some(), |p| p.lost),
            };
            let (groups, held) = match listing {
                Some(listed) => listed_groups(listed, search, high, fetch_batch),
                None if high > 0 && since.is_some() => {
                    let listed = conn.list_counted(search, Effort::Full).await?;
                    listed_groups(listed, search, high, fetch_batch)
                }
                None => {
                    let whole_from = if is_fresh { Some(conn.extent().await?) } else { None };
                    let held = Held::UpTo { highest: high, whole_from };
                    (full_range_groups(high, fetch_batch), held)
                }
            };
            // The progress denominator: the in-window count when bounded, else the
            // mailbox's message count from SELECT.
            let total = match &held {
                Held::Listed(listing, _) => Some(listing.uids.range(..=high).count()),
                Held::UpTo { .. } => select.exists.and_then(|n| usize::try_from(n).ok()),
            };
            let until = high.saturating_add(1);
            let completion = Completion::Backfill { frontier, is_fresh, until };
            // An empty window or mailbox has no group to carry the completing cursor. A fresh
            // pass reconciles against what is listed (tombstoning every other local row); a
            // resume just completes.
            if groups.is_empty() {
                let last = last_chunk(
                    conn,
                    held,
                    Scanned::default(),
                    completion,
                    total,
                    detail,
                    mailbox,
                    uid_validity,
                    &ungiven,
                );
                yield within(ungiven.onto(Box::pin(last).await?), window);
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
                &ungiven,
            );
            for await chunk in scan {
                yield within(ungiven.onto(chunk?), window);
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
            listing,
            fetch_batch,
            search,
            detail,
        )
        .await?;
        let (mode, present) = match &delta.end {
            End::Listed(present, _) if delta.stopped.is_none() => {
                (PassMode::Reconcile, present.clone())
            }
            _ => (PassMode::Additive, BTreeSet::new()),
        };
        let chunks = split_page(
            mode,
            delta.changed,
            delta.patched,
            delta.removed,
            keys_of(present, mailbox, uid_validity),
            delta.total,
            chunk_size,
        );
        for chunk in chunks {
            yield within(chunk, window);
        }
        if let Some(Stopped { at, refusal }) = delta.stopped {
            ungiven.note(delta.unread, mailbox, uid_validity);
            // Below `at` nothing is left to fetch. Every change since the cursor is still to be told
            // as a whole, so the baseline stays, and the next pass lists the folder. Where no
            // arrival was settled the position is still the cursor's own.
            let reached = MailboxCursor {
                uid_next: at,
                reconciled: false,
                lost: prior.lost || matches!(delta.end, End::Unproven { untold: true }),
                ..prior
            };
            if at > prior.uid_next {
                let reached = reached.encode();
                let chunk = EmailChunk::additive(Vec::new(), Vec::new(), delta.total, reached);
                yield ungiven.onto(chunk);
            }
            Err(refusal)?;
            return;
        }
        ungiven
            .note_held(conn, delta.unread, mailbox, uid_validity)
            .await?;
        // A band in progress rides through the delta on the same UID space (`crate::band`).
        let next = MailboxCursor {
            uid_validity,
            uid_next,
            highest_modseq: select.highest_modseq,
            backfill_low: None,
            reconciled: false,
            version: crate::cursor::CURSOR_VERSION,
            band_low: prior.band_low,
            lost: prior.lost,
        };
        let additive = |next: MailboxCursor| {
            EmailChunk::additive(Vec::new(), Vec::new(), delta.total, next.encode())
        };
        let last = match delta.end {
            // The keys went out with the chunks before.
            End::Listed(_, proof) => {
                let next = proof.settled(next).encode();
                proof.last_chunk(Vec::new(), Vec::new(), delta.total, next)
            }
            End::Changes(proof) => additive(proof.settled(next)),
            End::Unchanged => additive(prior),
            End::Unproven { untold } => additive(MailboxCursor {
                lost: prior.lost || untold,
                ..next
            })
            .with_unproven(ListedAfter::LostCheckpoint),
        };
        yield ungiven.onto(last);
    }
}

/// `prior` where the folder can be read on from it, and `None` where it counts as lost: the folder
/// is then backfilled afresh, checkpoint by checkpoint, and reconciled.
///
/// - **Another `UIDVALIDITY`** voids every key.
/// - **No `HIGHESTMODSEQ`, on a session that has QRESYNC now.** There is nothing to ask
///   `CHANGEDSINCE` from, and a delta that recorded the current value would hide for good what
///   changed before it. A backfill in progress records its own baseline and goes on.
/// - **A `HIGHESTMODSEQ` below the cursor's.** It never goes back (RFC 7162 §3.1.2), so the mailbox
///   was restored from a backup, in which mail expunged since is there again under its old UID. A
///   delta would find such a message listed and never fetch it. A server without mod-sequences
///   cannot show this.
/// - **A stated `UIDNEXT` below the cursor's** may hand out a UID a second time (a mailbox restored
///   from a backup), and then a held key names another message. A server that computes `UIDNEXT`
///   from its highest UID does the same whenever the newest message goes, reusing nothing, and no
///   answer tells the two apart. A `UIDNEXT` this client derived says nothing, and `select` has the
///   server's own.
///
/// A backfill in progress keeps what it read when `UIDNEXT` goes back, or a folder whose newest
/// messages come and go would start over at each pass and never end. It goes on from the lower
/// `UIDNEXT`, so a UID handed out again is fetched again by the delta after it, and that delta
/// lists the folder.
fn continued(prior: MailboxCursor, select: &SelectData, qresync: bool) -> Option<MailboxCursor> {
    if prior.uid_validity != select.uid_validity {
        return None;
    }
    let backfilling = prior.backfill_low.is_some();
    if qresync && select.highest_modseq.is_some() && prior.highest_modseq.is_none() && !backfilling
    {
        return None;
    }
    let restored = matches!(
        (select.highest_modseq, prior.highest_modseq),
        (Some(now), Some(then)) if now < then
    );
    if restored {
        return None;
    }
    match select
        .uid_next
        .filter(|&uid_next| uid_next < prior.uid_next)
    {
        None => Some(prior),
        Some(uid_next) => backfilling.then_some(MailboxCursor { uid_next, ..prior }),
    }
}

/// The descending UID groups of a backfill that fetches what `listed`, the answer to `search`,
/// names up to `high`.
fn listed_groups(
    listed: Listing,
    search: DatedSearch<'_>,
    high: u32,
    fetch_batch: usize,
) -> (Vec<Group>, Held<'_>) {
    let descending: Vec<u32> = listed.uids.range(..=high).rev().copied().collect();
    let groups = list_groups(&descending, fetch_batch);
    (groups, Held::Listed(listed, search))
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
