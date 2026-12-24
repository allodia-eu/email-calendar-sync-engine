//! The QRESYNC incremental delta (RFC 7162) — flag changes and expunges of
//! already-synced mail, reconciled without re-downloading their metadata.
//!
//! Without QRESYNC, [`crate::resync`] learns the same two facts by reading the flags of
//! every held message and the set still present. When the session negotiated QRESYNC
//! ([`Connection::negotiate_qresync`]) and the cursor carries a prior `HIGHESTMODSEQ`,
//! this module asks the server for only what moved instead.
//!
//! The prior cursor's `UIDNEXT` splits the UID space, and the two halves are worth
//! different amounts of network:
//!
//! - **below it** the message is already stored, and its content cannot have moved — IMAP has no
//!   in-place edit, so an edit or a move mints a new UID. `FLAGS` is therefore the whole of what a
//!   `CHANGEDSINCE` row there can be reporting, and each becomes a [`MailStateChange`] the store
//!   applies to that row's state columns. This is the half a "mark all read" lands in: it used to
//!   return every changed message's `ENVELOPE` and `BODYSTRUCTURE` to write a flag bitfield.
//! - **at or above it** the message is new to us, so it comes back with the full metadata a first
//!   sync needs, as `changed`.
//!
//! `* VANISHED (EARLIER) <set>` rides the first command, whose range is exactly the
//! space an expunge can remove something we hold from; those UIDs become the page's
//! `removed` keys, so the store tombstones them inline.
//!
//! **That names what was expunged since the baseline, never what was gone by then.** A cursor
//! whose pass did not leave the folder reconciled
//! ([`MailboxCursor::reconciled`](crate::cursor::MailboxCursor::reconciled); a resumed backfill,
//! which saw only its own part of the folder) may therefore stand over stored mail no delta will
//! ever name. From such a cursor, or when a `VANISHED` could not be read whole, the delta also
//! lists the folder's UIDs, one `UID SEARCH` within
//! the window, and **reconciles** against them: a stored message the server no longer has is
//! tombstoned, nothing is fetched again, and the cursor it ends on needs no second listing. Where
//! that listing is not whole the pass removes what vanished and nothing else ([`Delta::short`]).
//!
//! A `CHANGEDSINCE` row that names no message is a change nothing would tell of again, so the pass
//! reads the flags of every message instead ([`resync_page`]).
//!
//! The pass is a **single page** — for periodic sync the changed set is what moved
//! since the last sync, but a bulk server-side change returns every changed message in
//! one response, so this does **not** divide by `fetch_batch`. Only a
//! server that stops at its `MESSAGELIMIT` (RFC 9738) is asked again by UID range. It also fetches
//! from UID 1 regardless of any sync-depth window, and that is safe from both halves: a
//! state change for an out-of-window message applies as an `UPDATE` matching no row, and
//! an arrival above `UIDNEXT` — which is what filing an old message into the folder mints,
//! since IMAP has no in-place edit — is dropped on apply by `SyncWindow::admits`. The new baseline
//! is the SELECT-time `HIGHESTMODSEQ`, already encoded into `next_cursor` by
//! [`crate::sync::delta`] before this is called.

use std::{cmp::Reverse, collections::BTreeSet};

use engine_core::{
    ids::{MailboxId, ProviderKey},
    mail::MailStateChange,
    sync::SyncState,
};
use engine_provider::{MessageDetail, SyncKind};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::{
    error::{ImapError, ImapResult},
    mail::{flags_to_keywords, message_from_fetch, message_key},
    message_limit::{cut_off, refused_for_size},
    parse::FetchRow,
    parse_qresync::Vanished,
    resync::{range_sets, resync_page},
    sync::Delta,
    transport::Connection,
    transport_search::DatedSearch,
    unanswered::{answers_every_uid, ask_again},
};

/// The `FETCH` items a state-only row needs: the identity and the whole flag set.
///
/// `FLAGS` is the complete set, not a diff, which is what makes the resulting
/// [`MailStateChange`] idempotent on replay.
const STATE_ITEMS: &str = "UID FLAGS";

/// What the prior cursor says a delta may build on.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Baseline {
    /// The `HIGHESTMODSEQ` changes are asked since.
    pub modseq: u64,
    /// The prior `UIDNEXT`: every UID under it was already synced.
    pub synced_below: u32,
    /// Whether the prior pass left the folder reconciled, so what vanished since is all that can
    /// be gone. Without it the delta lists the folder (module docs).
    pub reconciled: bool,
}

/// Fetches the QRESYNC delta since `baseline` over the bound mailbox: state changes
/// for already-synced mail, full metadata for new arrivals, and the vanished UIDs
/// (expunges) as `removed` keys.
///
/// `uid_next` is the one this `SELECT` reported, and `next_cursor` already carries the new
/// `HIGHESTMODSEQ` baseline; `uid_validity` keys the objects. `since` is the sync-depth floor the
/// listing of an unreconciled folder keeps to; the delta itself takes no date.
#[allow(clippy::too_many_arguments)] // the listing inputs are all distinct
pub(crate) async fn delta_page<S>(
    conn: &mut Connection<S>,
    mailbox: &MailboxId,
    uid_validity: u32,
    next_cursor: SyncState,
    baseline: Baseline,
    uid_next: u32,
    since: Option<&str>,
    detail: MessageDetail,
) -> ImapResult<Delta>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let Baseline {
        modseq,
        synced_below,
        reconciled,
    } = baseline;
    // Nothing was synced below UID 1, so there is no state half and nothing an expunge
    // could remove — the whole mailbox is new arrivals.
    let limit = conn.negotiated.within_message_limit(0);
    let Some((state_rows, vanished)) = changes_below(conn, synced_below, modseq, limit).await?
    else {
        return resync_page(
            conn,
            mailbox,
            uid_validity,
            next_cursor,
            synced_below,
            uid_next,
            since,
            limit,
            detail,
        )
        .await;
    };

    // Every UID at or above the prior UIDNEXT was assigned after the baseline, so all of
    // them are changed and `CHANGEDSINCE` would only restate that. They end below the current
    // UIDNEXT, as the cursor this pass writes does: what arrives after it is the next delta's.
    let arriving = range_sets(synced_below, uid_next, limit);
    let mut arrivals: Vec<FetchRow> = Vec::new();
    for set in arriving {
        arrivals.extend(conn.uid_fetch_metadata(&set, detail).await?);
    }
    let answered: BTreeSet<u32> = arrivals
        .iter()
        .filter(|row| row.is_message())
        .map(|row| row.uid)
        .collect();

    let removed: Vec<ProviderKey> = vanished
        .uids
        .iter()
        .map(|&uid| message_key(mailbox.as_str(), uid_validity, uid))
        .collect();
    // Listed after the arrivals, so every message the pass stores is in it unless it went
    // meanwhile.
    let mut short = false;
    let mut kind = SyncKind::Delta;
    let mut present = if reconciled && vanished.whole {
        BTreeSet::new()
    } else {
        let search = DatedSearch {
            since,
            ..DatedSearch::default()
        };
        kind = SyncKind::Snapshot;
        let listed = conn.uid_search_dated(search).await?;
        short = !listed.whole;
        listed.uids
    };
    // An arrival that gave nothing was expunged meanwhile, or not given.
    let mut missing: BTreeSet<u32> = if answers_every_uid(&answered, synced_below, uid_next) {
        BTreeSet::new()
    } else if kind == SyncKind::Snapshot {
        present.clone()
    } else {
        let search = DatedSearch {
            since,
            lowest: Some(synced_below),
            highest: Some(uid_next - 1),
            ..DatedSearch::default()
        };
        let listed = conn.uid_search_dated(search).await?;
        short = !listed.whole;
        listed.uids
    };
    if short {
        kind = SyncKind::Delta;
        present.clear();
    }
    missing.retain(|uid| (synced_below..uid_next).contains(uid) && !answered.contains(uid));
    let again = ask_again(conn, missing, detail).await?;
    arrivals.extend(again.rows);
    // Newest UID first, so a streaming host renders the most recent arrivals first —
    // the same ordering the snapshot/new-arrivals paths use.
    arrivals.sort_unstable_by_key(|row| Reverse(row.uid));

    let mut changed = Vec::new();
    let mut patched: Vec<MailStateChange> = Vec::new();
    for row in &arrivals {
        // A solicited row carries `INTERNALDATE`, and `ENVELOPE` where asked. A row without
        // is an *unsolicited* flag-only `* n FETCH (UID x FLAGS (..))` the server may
        // interleave once CONDSTORE is on, for a message another client changed
        // mid-fetch (RFC 7162 §3.2). Mapping it as a message would build an
        // empty-envelope object that overwrites good metadata — but it is a perfectly
        // good state change, which is what the flags it carries were announcing.
        //
        // One below the floor is mail already stored. Its content cannot have moved (IMAP has no
        // in-place edit), so taking it as an arrival would rewrite a payload this pass had no
        // reason to touch.
        if row.is_message() && row.uid >= synced_below {
            changed.push(message_from_fetch(row, mailbox, uid_validity));
        } else {
            patched.push(state_change(row, mailbox, uid_validity));
        }
    }
    patched.extend(
        state_rows
            .iter()
            .map(|row| state_change(row, mailbox, uid_validity)),
    );

    Ok(Delta {
        kind,
        changed,
        patched,
        removed,
        present,
        unread: again.unread,
        short,
        total: None,
        next_cursor,
    })
}

/// What changed and what vanished below `synced_below` since `modseq`, or `None` when a row named
/// no message.
///
/// One command for the whole range, since what it answers is what moved. It names more messages
/// than a `MESSAGELIMIT` allows, so where the server says it stopped at `limit`, answers that many
/// rows or will not begin, the range is asked again in parts of `limit` UIDs.
async fn changes_below<S>(
    conn: &mut Connection<S>,
    synced_below: u32,
    modseq: u64,
    limit: usize,
) -> ImapResult<Option<(Vec<FetchRow>, Vanished)>>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let Some(all) = range_sets(1, synced_below, 0).pop() else {
        return Ok(Some((Vec::new(), Vanished::default())));
    };
    let parts = range_sets(1, synced_below, limit);
    match conn.uid_fetch_changedsince(&all, STATE_ITEMS, modseq).await {
        Ok(changed) if changed.unplaced => return Ok(None),
        Ok(changed) if !changed.cut && (parts.len() == 1 || changed.rows.len() < limit) => {
            return Ok(Some((changed.rows, changed.vanished)));
        }
        Ok(_) if parts.len() == 1 => return Err(cut_off()),
        Ok(_) => {}
        Err(ImapError::No(reply)) if parts.len() > 1 && refused_for_size(&reply) => {}
        Err(err) => return Err(err),
    }
    let mut rows = Vec::new();
    let mut vanished = Vanished::default();
    for set in parts {
        let changed = conn
            .uid_fetch_changedsince(&set, STATE_ITEMS, modseq)
            .await?;
        if changed.cut {
            return Err(cut_off());
        }
        if changed.unplaced {
            return Ok(None);
        }
        rows.extend(changed.rows);
        vanished.uids.extend(changed.vanished.uids);
        vanished.whole &= changed.vanished.whole;
    }
    Ok(Some((rows, vanished)))
}

/// The state change one `FLAGS` row reports.
///
/// It carries the keyword set alone, which is what an IMAP message stores today. That is a
/// **gap, not a protocol fact**: RFC 7162 §3.1.2 defines a per-message `MODSEQ`, and §3.1.4.1
/// says a CONDSTORE-enabled session returns it on every untagged `FETCH` whether or not it was
/// asked for — so these rows already carry one and this adapter simply does not parse it
/// ([`FetchRow`] has no field for it). Storing it is the prerequisite for `STORE
/// (UNCHANGEDSINCE …)`, the conditional write that would give IMAP mail the write guard no
/// provider has yet; it belongs with that work, not here. IMAP has no per-message modification
/// *time* either way.
///
/// Until then the change is silent about the token rather than claiming it is absent, and the
/// store keeps whatever it holds instead of blanking it
/// ([`RevisionTokens::or`](engine_core::version::RevisionTokens::or)).
pub(crate) fn state_change(
    row: &FetchRow,
    mailbox: &MailboxId,
    uid_validity: u32,
) -> MailStateChange {
    MailStateChange::keywords(
        message_key(mailbox.as_str(), uid_validity, row.uid),
        flags_to_keywords(&row.flags),
    )
}

#[cfg(test)]
#[path = "qresync_tests.rs"]
mod tests;
