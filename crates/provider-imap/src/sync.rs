//! IMAP snapshot/delta paging — the per-mailbox sync logic behind
//! [`Provider::stream_email`](engine_provider::Provider::stream_email).
//!
//! Each call `SELECT`s the bound mailbox (reading its current `UIDVALIDITY`/
//! `UIDNEXT`) and fetches one **UID window**, newest UIDs first, so a streaming host
//! renders recent mail first. The window descends across pages; the next boundary
//! travels in the opaque [`PageToken`]. The pass is:
//!
//! - a **snapshot** on the first sync (no cursor) or when `UIDVALIDITY` changed since the cursor (a
//!   reset — the IMAP analogue of JMAP `cannotCalculateChanges`): every existing UID is
//!   rediscovered and carried in `present`, so the store tombstones whatever is now absent
//!   (expunged or renumbered);
//! - a **delta** otherwise. On a QRESYNC session ([`crate::qresync`]) with a prior `HIGHESTMODSEQ`
//!   baseline, the delta reconciles flag changes **and** expunges of already-synced messages too
//!   (`CHANGEDSINCE`/`VANISHED`, RFC 7162). Without QRESYNC the delta reads the flags of every held
//!   message and the set still present, and reconciles against it ([`crate::resync`]).

use std::{cmp::Reverse, collections::BTreeSet};

use engine_core::{
    ids::{MailboxId, ProviderKey},
    mail::Message,
    sync::SyncState,
};
use engine_provider::{MessageDetail, PageToken, SyncKind, SyncPage};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::{
    cursor::{self, MailboxCursor},
    error::ImapResult,
    mail::{message_from_fetch, message_key},
    metadata_fetch::fetch_items,
    parse::{FetchRow, SelectData},
    qresync::Baseline,
    transport::Connection,
};

/// Fetches one page of the bound mailbox's mail since `cursor`, continuing from
/// `page` (a UID boundary) and bounded by `limit` (`0` means the whole window in
/// one page).
///
/// `since` is the optional sync-depth window floor (an IMAP `dd-Mon-yyyy` date): when
/// set, a **snapshot** fetches only mail delivered on or after it (found via
/// `UID SEARCH SINCE`), so a large mailbox syncs just recent messages. A delta issues no
/// `SEARCH`, so this never narrows one — the orchestrator drops an out-of-window arrival on
/// apply instead (`SyncWindow::admits`) — nor does it change paging once the floor is set.
// The streaming path drives [`sync_page_selected`] directly with its own `SELECT`;
// this `SELECT`-and-page wrapper now exists only to exercise that page logic in the
// offline `sync_tests`.
#[cfg(test)]
pub(crate) async fn sync_page<S>(
    conn: &mut Connection<S>,
    mailbox: &MailboxId,
    cursor: Option<&SyncState>,
    page: Option<&PageToken>,
    limit: usize,
    since: Option<&str>,
) -> ImapResult<SyncPage<Message>>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let detail = MessageDetail::Full;
    // A QRESYNC session opens the mailbox CONDSTORE-aware so the SELECT carries
    // `[HIGHESTMODSEQ n]` — the baseline the cursor records for the next delta.
    let qresync = conn.qresync_enabled();
    let select = if qresync {
        conn.select_condstore(mailbox.as_str()).await?
    } else {
        conn.select(mailbox.as_str()).await?
    };
    let uid_next = conn.open_uid_next().await?;
    sync_page_selected(
        conn, mailbox, &select, uid_next, cursor, page, limit, since, detail,
    )
    .await
}

/// The page logic **after** the `SELECT`, taking already-read [`SelectData`] and the
/// resolved `UIDNEXT` — so a caller that has already selected the mailbox (the
/// streaming path) drives the delta/reset page without a redundant second `SELECT`.
#[allow(clippy::too_many_arguments)] // the post-SELECT page inputs are all distinct
pub(crate) async fn sync_page_selected<S>(
    conn: &mut Connection<S>,
    mailbox: &MailboxId,
    select: &SelectData,
    uid_next: u32,
    cursor: Option<&SyncState>,
    page: Option<&PageToken>,
    limit: usize,
    since: Option<&str>,
    detail: MessageDetail,
) -> ImapResult<SyncPage<Message>>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let limit = conn.negotiated.within_message_limit(limit);
    let qresync = conn.qresync_enabled();
    let uid_validity = select.uid_validity;
    let next_cursor = MailboxCursor {
        uid_validity,
        uid_next,
        highest_modseq: select.highest_modseq,
        backfill_low: None,
        version: crate::cursor::CURSOR_VERSION,
        band_low: None,
        lost: false,
        // Every page-path pass ends in a reconcile, or in a QRESYNC delta that misses nothing,
        // or skips a folder whose prior cursor already was.
        reconciled: true,
    }
    .encode();

    // First sync, or a UIDVALIDITY reset, is a snapshot from UID 1; a matching
    // cursor is a delta from its watermark. One extra case re-snapshots: a QRESYNC
    // session inheriting a **pre-QRESYNC cursor** (matching validity but no modseq
    // baseline — an upgrade). A plain new-arrivals delta there would record the fresh
    // HIGHESTMODSEQ while never fetching the flag/expunge changes to already-synced
    // mail that predate this session, so a future `CHANGEDSINCE` (past those changes)
    // would never reconcile them. Re-snapshotting once both reconciles them and
    // establishes the baseline; thereafter deltas are incremental. Without QRESYNC the
    // matching cursor stays a delta, which `crate::resync` reconciles.
    let prior = cursor.and_then(MailboxCursor::current);
    let needs_baseline = qresync
        && select.highest_modseq.is_some()
        && prior.is_some_and(|p| p.highest_modseq.is_none());
    let (kind, low_bound) = match prior {
        Some(p) if p.uid_validity == uid_validity && !needs_baseline => {
            (SyncKind::Delta, p.uid_next)
        }
        _ => (SyncKind::Snapshot, 1),
    };

    // QRESYNC incremental delta (RFC 7162): an enabled session with a prior
    // HIGHESTMODSEQ baseline reconciles flag changes AND expunges of already-synced
    // mail — not just new arrivals. A session without QRESYNC reads the same two facts
    // the long way (`crate::resync`), and so does one whose mailbox states no HIGHESTMODSEQ
    // (`NOMODSEQ`) or a lower one than the baseline: changes below the baseline would be in no
    // answer to a `CHANGEDSINCE` from it. `low_bound` is the prior UIDNEXT, which splits the
    // already-synced mail from the arrivals.
    if let (SyncKind::Delta, true, Some(prior)) = (kind, qresync, prior)
        && let Some(modseq) = prior.highest_modseq
        && select.highest_modseq.is_some_and(|now| now >= modseq)
    {
        return crate::qresync::delta_page(
            conn,
            mailbox,
            uid_validity,
            next_cursor,
            Baseline {
                modseq,
                synced_below: prior.uid_next,
                reconciled: prior.reconciled,
            },
            uid_next,
            since,
            detail,
        )
        .await;
    }
    if let (SyncKind::Delta, false, Some(p)) = (kind, qresync, prior)
        && crate::resync::unchanged(&conn.negotiated, &p, uid_next, select.highest_modseq)
    {
        return Ok(empty_page(SyncKind::Delta, next_cursor, None));
    }
    if kind == SyncKind::Delta {
        return crate::resync::resync_page(
            conn,
            mailbox,
            uid_validity,
            next_cursor,
            low_bound,
            uid_next,
            since,
            limit,
            detail,
        )
        .await;
    }
    let total = match kind {
        SyncKind::Snapshot => Some(usize::try_from(select.exists).unwrap_or(usize::MAX)),
        SyncKind::Delta => None,
    };

    // A sync-depth window bounds a snapshot to recent mail (a delta is already
    // new-arrivals-only, so the window never applies to it).
    if let (SyncKind::Snapshot, Some(date)) = (kind, since) {
        return windowed_snapshot(
            conn,
            mailbox,
            uid_validity,
            next_cursor,
            page,
            limit,
            date,
            detail,
        )
        .await;
    }

    // The highest UID this page covers: the continuation boundary, else the newest.
    let newest = uid_next.saturating_sub(1);
    let high = page
        .and_then(cursor::page_high)
        .unwrap_or(newest)
        .min(newest);
    if high < low_bound {
        // An empty mailbox snapshot, or a delta with no new arrivals.
        return Ok(empty_page(kind, next_cursor, total));
    }

    // Collect up to `limit` messages, newest UID first, widening the UID window
    // downward over gaps (expunged UIDs) so a page carries a full `limit` of
    // *messages* — not a `limit`-wide span of UID slots that gaps could leave
    // near-empty. `limit == 0` means "the whole remaining window in one page" (the
    // drain default).
    let target = if limit == 0 { usize::MAX } else { limit };
    let chunk = if limit == 0 {
        high - low_bound + 1
    } else {
        u32::try_from(limit).unwrap_or(u32::MAX)
    };

    let mut rows: Vec<FetchRow> = Vec::new();
    let mut named: Vec<u32> = Vec::new();
    let mut window_high = high;
    let reached_floor = loop {
        let window_low = low_bound.max(window_high.saturating_sub(chunk.saturating_sub(1)));
        let mut fetched = conn
            .uid_fetch(&format!("{window_low}:{window_high}"), fetch_items(detail))
            .await?;
        named.extend(take_flag_rows(&mut fetched));
        rows.append(&mut fetched);
        if window_low == low_bound {
            break true;
        }
        if rows.len() >= target {
            break false;
        }
        window_high = window_low - 1;
    };

    // Keep the newest `target` messages; any older overshoot is re-fetched by the
    // next page (whose window ends strictly below the lowest kept UID, so no
    // duplication).
    rows.sort_unstable_by_key(|row| row.uid);
    let overshoot = rows.len() > target;
    let start = rows.len().saturating_sub(target);
    conn.settle_attachments(&mut rows[start..], detail).await?;
    let kept = &rows[start..];

    // `FETCH` returns ascending UID; reverse so the page renders newest-first.
    let messages: Vec<Message> = kept
        .iter()
        .rev()
        .map(|row| message_from_fetch(row, mailbox, uid_validity))
        .collect();
    let present = match kind {
        SyncKind::Snapshot => {
            let present = messages.iter().map(|m| m.id.key().clone()).collect();
            with_named(present, named, mailbox, uid_validity)
        }
        SyncKind::Delta => Vec::new(),
    };

    // There is more below this page iff we capped an overshoot or stopped before
    // reaching the floor; the next window ends just below the lowest kept UID.
    let more_below = overshoot || !reached_floor;
    let next_page = if more_below {
        kept.first()
            .and_then(|row| row.uid.checked_sub(1))
            .filter(|&boundary| boundary >= low_bound)
            .map(cursor::page_token)
    } else {
        None
    };

    Ok(SyncPage {
        kind,
        changed: messages,
        patched: Vec::new(),
        removed: Vec::new(),
        present,
        next_page,
        next_cursor,
        total,
    })
}

/// Runs the sync-depth-windowed snapshot for `date`: `UID SEARCH SINCE` finds
/// the in-window UIDs, then [`windowed_snapshot_page`] pages them. Fetching **only** the
/// reported UIDs — never the whole UID range above the oldest of them — keeps the
/// download bounded when moved/imported mail scrambles the UID-vs-date order (the cause
/// of a 3-month window otherwise pulling tens of thousands of old messages). No matches
/// is an empty snapshot that still tombstones stale rows below the window.
#[allow(clippy::too_many_arguments)] // the listing inputs are all distinct
async fn windowed_snapshot<S>(
    conn: &mut Connection<S>,
    mailbox: &MailboxId,
    uid_validity: u32,
    next_cursor: SyncState,
    page: Option<&PageToken>,
    limit: usize,
    date: &str,
    detail: MessageDetail,
) -> ImapResult<SyncPage<Message>>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let mut in_window = conn.uid_search_since(date).await?;
    if in_window.is_empty() {
        return Ok(empty_page(SyncKind::Snapshot, next_cursor, Some(0)));
    }
    in_window.sort_unstable();
    windowed_snapshot_page(
        conn,
        mailbox,
        uid_validity,
        next_cursor,
        &in_window,
        page,
        limit,
        detail,
    )
    .await
}

/// Fetches one page of a **sync-depth-windowed** snapshot: only the UIDs `UID SEARCH
/// SINCE` reported in window (`in_window`, ascending), newest-first, `limit` per page
/// (`0` = the whole remaining window). So a large mailbox downloads exactly the recent
/// mail — never the whole UID range above the oldest in-window message — and `fetched`
/// can never overshoot the in-window `total`. `page` is the exclusive high boundary (the
/// lowest UID the prior page kept); `None` starts from the newest.
#[allow(clippy::too_many_arguments)] // the listing inputs are all distinct
async fn windowed_snapshot_page<S>(
    conn: &mut Connection<S>,
    mailbox: &MailboxId,
    uid_validity: u32,
    next_cursor: SyncState,
    in_window: &[u32],
    page: Option<&PageToken>,
    limit: usize,
    detail: MessageDetail,
) -> ImapResult<SyncPage<Message>>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let total = Some(in_window.len());
    // Resume below the prior page's lowest kept UID (the opaque boundary), newest-first.
    let boundary = page.and_then(cursor::page_high);
    let mut pending: Vec<u32> = in_window
        .iter()
        .copied()
        .filter(|&uid| boundary.is_none_or(|b| uid < b))
        .collect();
    pending.sort_unstable_by_key(|&uid| Reverse(uid)); // descending: newest first
    let take = if limit == 0 {
        pending.len()
    } else {
        limit.min(pending.len())
    };
    let chunk = &pending[..take];
    if chunk.is_empty() {
        // Drained: a final empty page; the streaming loop's accumulated `present` (every
        // in-window key) is what tombstones anything now outside the window.
        return Ok(empty_page(SyncKind::Snapshot, next_cursor, total));
    }
    // Fetch exactly these UIDs as a compact set (`5,7,10:12`), so the request — and the
    // download — is bounded to the window, not a range spanning the whole mailbox.
    let mut set = chunk.to_vec();
    set.sort_unstable();
    let mut rows = conn.uid_fetch_metadata(&uid_set_spec(&set), detail).await?;
    let named = take_flag_rows(&mut rows);
    rows.sort_unstable_by_key(|row| Reverse(row.uid)); // newest first for display
    let messages: Vec<Message> = rows
        .iter()
        .map(|row| message_from_fetch(row, mailbox, uid_validity))
        .collect();
    let present = messages.iter().map(|m| m.id.key().clone()).collect();
    let present = with_named(present, named, mailbox, uid_validity);
    // More remains iff any in-window UID falls below the lowest we just took.
    let lowest = *chunk.iter().min().expect("chunk is non-empty");
    let next_page = in_window
        .iter()
        .any(|&uid| uid < lowest)
        .then(|| cursor::page_token(lowest));
    Ok(SyncPage {
        kind: SyncKind::Snapshot,
        changed: messages,
        patched: Vec::new(),
        removed: Vec::new(),
        present,
        next_page,
        next_cursor,
        total,
    })
}

/// Takes out of `rows` those that are no message ([`FetchRow::is_message`]), and answers their
/// UIDs: a flag change the server interleaved, which the next delta reports since the cursor is
/// from before it, or a message whose content did not come.
pub(crate) fn take_flag_rows(rows: &mut Vec<FetchRow>) -> Vec<u32> {
    rows.extract_if(.., |row| !row.is_message())
        .map(|row| row.uid)
        .collect()
}

/// `present` with the keys of `named` it lacks. A row that names a message proves the server
/// holds it, so a pass that stores nothing for the row must still not remove the copy held.
pub(crate) fn with_named(
    mut present: Vec<ProviderKey>,
    named: Vec<u32>,
    mailbox: &MailboxId,
    uid_validity: u32,
) -> Vec<ProviderKey> {
    if named.is_empty() {
        return present;
    }
    let named: BTreeSet<ProviderKey> = named
        .into_iter()
        .map(|uid| message_key(mailbox.as_str(), uid_validity, uid))
        .collect();
    let listed: BTreeSet<&ProviderKey> = present.iter().collect();
    let missing: Vec<ProviderKey> = named
        .into_iter()
        .filter(|key| !listed.contains(key))
        .collect();
    present.extend(missing);
    present
}

/// Compacts a **sorted-ascending** UID list into an IMAP sequence-set (`5,7,10:12`),
/// collapsing contiguous runs into ranges so the `UID FETCH` command stays short even
/// for a few hundred UIDs.
pub(crate) fn uid_set_spec(sorted: &[u32]) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut index = 0;
    while index < sorted.len() {
        let start = sorted[index];
        let mut end = start;
        while index + 1 < sorted.len() && sorted[index + 1] == end + 1 {
            end = sorted[index + 1];
            index += 1;
        }
        parts.push(if start == end {
            start.to_string()
        } else {
            format!("{start}:{end}")
        });
        index += 1;
    }
    parts.join(",")
}

/// A pass with no messages in range (empty mailbox snapshot, or a no-arrivals
/// delta): a single page that advances the cursor and tombstones via the empty
/// `present` (snapshot) or carries nothing (delta).
fn empty_page(kind: SyncKind, next_cursor: SyncState, total: Option<usize>) -> SyncPage<Message> {
    SyncPage {
        kind,
        changed: Vec::new(),
        patched: Vec::new(),
        removed: Vec::new(),
        present: Vec::new(),
        next_page: None,
        next_cursor,
        total,
    }
}

#[cfg(test)]
#[path = "sync_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "resync_tests.rs"]
mod resync_tests;
