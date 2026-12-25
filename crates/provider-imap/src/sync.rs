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
};
use engine_provider::MessageDetail;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::{
    cursor::MailboxCursor,
    error::ImapResult,
    parse::SelectData,
    qresync::Baseline,
    transport::Connection,
    transport_search::DatedSearch,
    unanswered::{Stopped, answers_every_uid},
    whole::{Listing, Proof},
};

/// What one delta found.
#[derive(Debug)]
pub(crate) struct Delta {
    pub(crate) changed: Vec<Message>,
    pub(crate) patched: Vec<MailStateChange>,
    pub(crate) removed: Vec<ProviderKey>,
    /// Messages that gave nothing twice, held or gone ([`crate::unanswered`]): new ones no
    /// content, and stored ones no flags.
    pub(crate) unread: BTreeSet<u32>,
    pub(crate) total: Option<usize>,
    /// Why the arrivals from a UID on are left to the next pass, whatever `end` says.
    pub(crate) stopped: Option<Stopped>,
    pub(crate) end: End,
}

/// What a delta may conclude.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum End {
    /// These are every message there is, so what they lack is gone.
    Listed(BTreeSet<u32>, Proof),
    /// Everything that changed since a cursor of a folder that was known whole.
    Changes(Proof),
    /// The server states that nothing changed, so the cursor stands as it was.
    Unchanged,
    /// Nothing about what is gone. `untold` when a message may have arrived that gave nothing and
    /// that nobody listed.
    Unproven { untold: bool },
}

impl End {
    /// The end of a delta that listed the folder, `present` being the listing and what the pass
    /// read besides, and `answered` the arrivals from `low` to below `end` whose content came. A
    /// pass that `stopped` says nothing of the arrivals from there on.
    pub(crate) fn of(
        present: Listing,
        answered: &BTreeSet<u32>,
        low: u32,
        end: u32,
        stopped: Option<&Stopped>,
    ) -> Self {
        let end = stopped.map_or(end, |stopped| stopped.at);
        match present.proof {
            Some(proof) => Self::Listed(present.uids, proof),
            None => Self::Unproven {
                untold: !answers_every_uid(answered, low, end),
            },
        }
    }
}

/// Reads what changed since `prior`, whose numbering and baseline are the open mailbox's own.
/// `uid_next` is the open mailbox's ([`Connection::known_uid_next`]), `listing` the folder as the
/// pass listed it already, `limit` the most UIDs one `FETCH` may name and `search` the window.
#[allow(clippy::too_many_arguments)] // the post-SELECT inputs are all distinct
pub(crate) async fn delta<S>(
    conn: &mut Connection<S>,
    mailbox: &MailboxId,
    select: &SelectData,
    uid_next: u32,
    prior: MailboxCursor,
    listing: Option<Listing>,
    limit: usize,
    search: DatedSearch<'_>,
    detail: MessageDetail,
) -> ImapResult<Delta>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let uid_validity = select.uid_validity;
    if conn.qresync_enabled() {
        // A mailbox that states no HIGHESTMODSEQ (`NOMODSEQ`) has changes no answer to a
        // `CHANGEDSINCE` would hold, so it is read the long way.
        if let Some(modseq) = prior
            .highest_modseq
            .filter(|_| select.highest_modseq.is_some())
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
                baseline,
                uid_next,
                listing,
                search,
                detail,
            )
            .await;
        }
    } else if crate::resync::unchanged(&conn.negotiated, &prior, uid_next, select.highest_modseq) {
        return Ok(Delta {
            changed: Vec::new(),
            patched: Vec::new(),
            removed: Vec::new(),
            unread: BTreeSet::new(),
            total: None,
            stopped: None,
            end: End::Unchanged,
        });
    }
    crate::resync::resync_page(
        conn,
        mailbox,
        uid_validity,
        prior.uid_next,
        uid_next,
        listing,
        search,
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
