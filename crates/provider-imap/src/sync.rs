//! The delta of the bound mailbox since a cursor that can be continued, on the two kinds of session
//! there are: [`crate::qresync`] where the server says what changed and what vanished, and
//! [`crate::resync`] where the flags of every held message and the set still present are read.
//!
//! A folder without such a cursor, a first sync's or a renumbered one's, is a backfill
//! ([`crate::stream`]), which is also what decides that a cursor can be continued.

use std::collections::BTreeSet;

use engine_core::{
    ids::{MailboxId, ProviderKey},
    mail::{MailStateChange, Message},
    sync::SyncState,
};
use engine_provider::{MessageDetail, SyncKind};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::{
    cursor::MailboxCursor, error::ImapResult, parse::SelectData, qresync::Baseline,
    transport::Connection,
};

/// What one delta found.
#[derive(Debug)]
pub(crate) struct Delta {
    /// Whether [`present`](Self::present) is every message there is, so what it lacks is gone, or
    /// [`removed`](Self::removed) says what went.
    pub(crate) kind: SyncKind,
    pub(crate) changed: Vec<Message>,
    pub(crate) patched: Vec<MailStateChange>,
    pub(crate) removed: Vec<ProviderKey>,
    pub(crate) present: BTreeSet<u32>,
    /// Messages that gave nothing twice, held or gone ([`crate::unanswered`]): new ones no
    /// content, and stored ones no flags.
    pub(crate) unread: BTreeSet<u32>,
    /// Whether the server held back which messages it has. `kind` is then [`SyncKind::Delta`]
    /// whatever the pass set out to read, and says nothing of what is gone.
    pub(crate) short: bool,
    pub(crate) total: Option<usize>,
    pub(crate) next_cursor: SyncState,
}

/// Reads what changed since `prior`, whose numbering and baseline are the open mailbox's own.
/// `uid_next` is the open mailbox's ([`Connection::open_uid_next`]), `limit` the most UIDs one
/// `FETCH` may name and `since` the window floor, an IMAP `dd-Mon-yyyy` date.
#[allow(clippy::too_many_arguments)] // the post-SELECT inputs are all distinct
pub(crate) async fn delta<S>(
    conn: &mut Connection<S>,
    mailbox: &MailboxId,
    select: &SelectData,
    uid_next: u32,
    prior: MailboxCursor,
    limit: usize,
    since: Option<&str>,
    detail: MessageDetail,
) -> ImapResult<Delta>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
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
        // Every delta reconciles, or is a QRESYNC one that misses nothing, or skips a folder whose
        // prior cursor already was.
        reconciled: true,
    }
    .encode();

    // A mailbox that states no HIGHESTMODSEQ (`NOMODSEQ`), or a lower one than the baseline, has
    // changes no answer to a `CHANGEDSINCE` from it would hold, so it is read the long way.
    if qresync
        && let Some(modseq) = prior.highest_modseq
        && select.highest_modseq.is_some_and(|now| now >= modseq)
    {
        let baseline = Baseline {
            modseq,
            synced_below: prior.uid_next,
            reconciled: prior.reconciled,
        };
        return crate::qresync::delta_page(
            conn,
            mailbox,
            uid_validity,
            next_cursor,
            baseline,
            uid_next,
            since,
            detail,
        )
        .await;
    }
    if !qresync
        && crate::resync::unchanged(&conn.negotiated, &prior, uid_next, select.highest_modseq)
    {
        return Ok(Delta {
            kind: SyncKind::Delta,
            changed: Vec::new(),
            patched: Vec::new(),
            removed: Vec::new(),
            present: BTreeSet::new(),
            unread: BTreeSet::new(),
            short: false,
            total: None,
            next_cursor,
        });
    }
    crate::resync::resync_page(
        conn,
        mailbox,
        uid_validity,
        next_cursor,
        prior.uid_next,
        uid_next,
        since,
        limit,
        detail,
    )
    .await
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

#[cfg(test)]
#[path = "sync_test_support.rs"]
pub(crate) mod test_support;

#[cfg(test)]
#[path = "sync_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "resync_tests.rs"]
mod resync_tests;
