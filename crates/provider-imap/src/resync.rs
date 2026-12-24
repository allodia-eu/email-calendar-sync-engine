//! The delta of a session without QRESYNC: what changed in the mail already synced, read the
//! way RFC 4549 §4.3 describes for a disconnected client.
//!
//! Without `CHANGEDSINCE`/`VANISHED` the server cannot say what moved, so this asks for the
//! current flags of every message below the prior `UIDNEXT` (one short line each) and fetches
//! the arrivals at or above it whole. The flags become [`MailStateChange`]s, which the store
//! writes to the state columns of the rows it holds and ignores for any it does not. The pass
//! **reconciles** against every message the server holds: a stored one it no longer has (expunged,
//! or moved by this or another client) is tombstoned at the end of the pass. Those are the ones
//! the window's listing names, and without a window the ones the two halves returned, where they
//! number what the mailbox holds, and else the ones a listing names ([`crate::whole`]). A message
//! of that set that gave no row is asked for again ([`crate::unanswered`]), its flags or its
//! content. Without a proof that they are all, the pass removes nothing ([`End::Unproven`]).
//! Yahoo takes this path because it advertises no QRESYNC, and its CONDSTORE could not stand in: it
//! confirms `ENABLE CONDSTORE` unadvertised, then refuses `CHANGEDSINCE`
//! (`docs/spec-deviations.md`, YAHOO-14).
//!
//! A sync-depth window bounds both halves through `UID SEARCH SINCE`, so mail outside it is
//! neither fetched nor counted present. Each `UID FETCH` names at most `limit` UIDs, because a
//! server may cap how many messages one command touches (RFC 9738 `MESSAGELIMIT`). Like the
//! QRESYNC delta, the pass is one page.
//!
//! A server that keeps a per-folder `HIGHESTMODSEQ` current without QRESYNC
//! ([`Extension::XymHighestModseq`]) says whether anything changed, though not what. A folder
//! whose `UIDNEXT` and `HIGHESTMODSEQ` both match the cursor's is skipped ([`unchanged`]): the
//! pass costs its `SELECT`. Mail that has aged out of a sync-depth window is then dropped on the
//! next pass that finds a change, as on the QRESYNC path.

use std::{cmp::Reverse, collections::BTreeSet};

use engine_core::{
    ids::MailboxId,
    mail::{MailStateChange, Message},
};
use engine_provider::MessageDetail;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::{
    capability::{Extension, Negotiated},
    cursor::MailboxCursor,
    error::ImapResult,
    mail::message_from_fetch,
    parse::FetchRow,
    qresync::state_change,
    sync::{Delta, End, uid_set_spec},
    transport::Connection,
    transport_search::DatedSearch,
    unanswered::{ask_again, ask_state_again},
    whole::{Counted, Effort, Listing},
};

/// The `FETCH` items for a message already stored: its identity and its whole flag set.
const STATE_ITEMS: &str = "UID FLAGS";

/// Whether the folder is as `prior` left it, so the delta has nothing to read. Only on a server
/// that states its `HIGHESTMODSEQ` moves on every change (elsewhere a reported value may not),
/// and only after a pass that left the folder reconciled
/// ([`MailboxCursor::reconciled`](crate::cursor::MailboxCursor::reconciled)).
pub(crate) fn unchanged(
    negotiated: &Negotiated,
    prior: &MailboxCursor,
    uid_next: u32,
    highest_modseq: Option<u64>,
) -> bool {
    negotiated.has(Extension::XymHighestModseq)
        && prior.reconciled
        && highest_modseq.is_some()
        && prior.highest_modseq == highest_modseq
        && prior.uid_next == uid_next
}

/// Whether the folder is as an unproven pass left it at `from`, on a session whose
/// `HIGHESTMODSEQ` says so: reading it again would find what that pass found.
pub(crate) fn quiet(
    negotiated: &Negotiated,
    qresync: bool,
    from: &MailboxCursor,
    uid_next: u32,
    highest_modseq: Option<u64>,
) -> bool {
    (qresync || negotiated.has(Extension::XymHighestModseq))
        && highest_modseq.is_some()
        && from.highest_modseq == highest_modseq
        && from.uid_next == uid_next
}

/// Builds the reconciling delta page for the bound mailbox. `synced_below` is the prior
/// cursor's `UIDNEXT`, `uid_next` the one this `SELECT` reported, `listing` the window's messages
/// where the pass has listed them, `search` the window, and `limit` the most UIDs one `FETCH` may
/// name (`0` for no cap).
#[allow(clippy::too_many_arguments)] // the post-SELECT page inputs are all distinct
pub(crate) async fn resync_page<S>(
    conn: &mut Connection<S>,
    mailbox: &MailboxId,
    uid_validity: u32,
    synced_below: u32,
    uid_next: u32,
    listing: Option<Listing>,
    search: DatedSearch<'_>,
    limit: usize,
    detail: MessageDetail,
) -> ImapResult<Delta>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let before = conn.extent().await?;
    let listing = match listing {
        None if !search.is_everything() => Some(conn.list_counted(search, Effort::Full).await?),
        listing => listing,
    };
    let held = match &listing {
        Some(listed) if listed.proof.is_some() || !search.is_everything() => {
            listed_sets(&listed.uids, 1, synced_below, limit)
        }
        _ => range_sets(1, synced_below, limit),
    };
    let arriving = match &listing {
        Some(listed) if listed.proof.is_some() => {
            listed_sets(&listed.uids, synced_below, uid_next, limit)
        }
        // An arrival nobody listed is asked for too, since no later pass would. One from before
        // the window is the caller's to drop.
        _ => range_sets(synced_below, uid_next, limit),
    };

    let mut patched: Vec<MailStateChange> = Vec::new();
    let mut flagged: BTreeSet<u32> = BTreeSet::new();
    for set in &held {
        for row in conn.uid_fetch_set(set, STATE_ITEMS).await? {
            // A bounded set returns only what it names, but a server may interleave an
            // unsolicited row for a message another client changed; one above the
            // watermark is an arrival, fetched whole below.
            if row.uid < synced_below {
                flagged.insert(row.uid);
                patched.push(state_change(&row, mailbox, uid_validity));
            }
        }
    }

    let mut arrivals: Vec<FetchRow> = conn.uid_fetch_metadata_sets(&arriving, detail).await?;
    arrivals.retain(|row| row.uid >= synced_below);
    // Every message a row named.
    let mut named: BTreeSet<u32> = arrivals.iter().map(|row| row.uid).collect();
    named.extend(&flagged);
    arrivals.retain(FetchRow::is_message);

    let mut present = match listing {
        Some(listed) => listed,
        None => match conn.count(before, &named, 0).await? {
            Counted::Whole(proof) => Listing {
                uids: BTreeSet::new(),
                proof: Some(proof),
            },
            // A message expunged meanwhile answered nothing, or one the server left out.
            Counted::Moved | Counted::Short => conn.list_counted(search, Effort::Full).await?,
        },
    };
    present.uids.append(&mut named);
    let unflagged: BTreeSet<u32> = between(&present.uids, 1, synced_below)
        .filter(|uid| !flagged.contains(uid))
        .collect();
    let state = ask_state_again(conn, unflagged, STATE_ITEMS, uid_next).await?;
    patched.extend(
        state
            .rows
            .iter()
            .map(|row| state_change(row, mailbox, uid_validity)),
    );
    let mut unread = state.unread;

    let mut missing: BTreeSet<u32> = between(&present.uids, synced_below, uid_next).collect();
    for row in &arrivals {
        missing.remove(&row.uid);
    }
    let again = ask_again(conn, missing, detail).await?;
    arrivals.extend(again.rows);
    unread.extend(again.unread);
    let stopped = again.stopped.or(state.stopped);
    arrivals.sort_unstable_by_key(|row| Reverse(row.uid));
    let answered: BTreeSet<u32> = arrivals.iter().map(|row| row.uid).collect();
    let changed: Vec<Message> = arrivals
        .iter()
        .map(|row| message_from_fetch(row, mailbox, uid_validity))
        .collect();

    Ok(Delta {
        total: Some(changed.len()),
        changed,
        patched,
        removed: Vec::new(),
        unread,
        end: End::of(present, &answered, synced_below, uid_next, stopped.as_ref()),
        stopped,
    })
}

/// The `uids` from `low` to below `end`.
fn between(uids: &BTreeSet<u32>, low: u32, end: u32) -> impl Iterator<Item = u32> {
    uids.range(low..end.max(low)).copied()
}

/// `low..high` as UID ranges of at most `limit` UIDs each (`0` = one range). A range can hold
/// no more messages than UIDs, so this respects a message cap whatever the gaps.
pub(crate) fn range_sets(low: u32, high: u32, limit: usize) -> Vec<String> {
    if high <= low {
        return Vec::new();
    }
    let step = u32::try_from(limit)
        .ok()
        .filter(|&step| step > 0)
        .unwrap_or(high - low);
    (low..high)
        .step_by(step as usize)
        .map(|start| format!("{start}:{}", start.saturating_add(step - 1).min(high - 1)))
        .collect()
}

/// The `uids` from `low` to below `end` as compact sets of at most `limit` UIDs each (`0` = one
/// set).
fn listed_sets(uids: &BTreeSet<u32>, low: u32, end: u32, limit: usize) -> Vec<String> {
    let uids: Vec<u32> = between(uids, low, end).collect();
    if uids.is_empty() {
        return Vec::new();
    }
    let step = if limit == 0 { uids.len() } else { limit };
    uids.chunks(step).map(uid_set_spec).collect()
}
