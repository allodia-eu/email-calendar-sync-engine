//! Per-mailbox unread and total counts: `LIST-STATUS` (RFC 5819) where the server has it,
//! else one `STATUS … (MESSAGES UNSEEN)` per mailbox (RFC 9051 §6.3.11). Both counts ride
//! the same `STATUS`, so the total costs no further round trip.
//!
//! IMAP puts the unread count nowhere in `LIST` — the folder list and the counts are
//! two different questions, and the naive shape asks the second one once per folder.
//! On an account with fifty folders that is fifty sequential round trips **per folder-list
//! sync**, which is why the extension exists: `LIST "" "*" RETURN (STATUS (MESSAGES UNSEEN))`
//! interleaves a `* STATUS` line with each `* LIST` line and answers both in one.
//!
//! The fallback is kept because the extension is optional — `providers.md`: "optional
//! capabilities, not assumptions" — and a server without it still owes the user a
//! folder badge. Its cost is bounded by [`MAX_STATUS_PROBES`]: past that the remaining
//! folders report no count rather than turning a sync into a minutes-long stall.
//!
//! `UNSEEN` in a `STATUS` response is a **count** of messages without `\Seen` (RFC 9051
//! §7.3.5), not the sequence number of the first unseen message that the same word means
//! in a `SELECT` response code. Only the former is read here.

use std::collections::HashMap;

use tokio::io::{AsyncRead, AsyncWrite};

use crate::{
    error::{ImapError, ImapResult},
    mail::is_hierarchy_level,
    parse::ListRow,
    tokenize::{Item, items_of},
    transport::Connection,
};

/// The per-mailbox counts of one `STATUS` pass, keyed by mailbox name as the server wrote it.
/// Each map is sparse: a mailbox the server sent no such attribute for is absent, not zero.
#[derive(Debug, Default)]
pub(crate) struct Counts {
    /// `UNSEEN`: messages without `\Seen`.
    pub(crate) unseen: HashMap<String, u32>,
    /// `MESSAGES`: every message in the mailbox, as the server counts them.
    pub(crate) messages: HashMap<String, u32>,
}

/// How many mailboxes the per-mailbox fallback will probe in one pass. A server
/// without `LIST-STATUS` pays one round trip each, so this bounds the tail: the
/// folders past it simply report no count (which renders as no badge) instead of
/// holding the folder-list sync open indefinitely. Sized well above a normal
/// account's folder count so that in practice it caps only pathological ones.
const MAX_STATUS_PROBES: usize = 100;

impl<S: AsyncRead + AsyncWrite + Unpin + Send> Connection<S> {
    /// `STATUS <mailbox> (MESSAGES UNSEEN)` — one mailbox's counts, each absent if the
    /// server answered without it.
    ///
    /// # Errors
    ///
    /// The classified failure of the `STATUS` command. A `NO` is *not* special-cased
    /// here; [`counts_by_probing`] decides what a refused mailbox means.
    pub(crate) async fn status_counts(
        &mut self,
        mailbox: &str,
    ) -> ImapResult<(Option<u32>, Option<u32>)> {
        let response = self
            .command(&format!(
                "STATUS {} (MESSAGES UNSEEN)",
                self.quoted_name(mailbox)
            ))
            .await?;
        let counts = parse_status_counts(response.untagged());
        Ok((
            counts.unseen.get(mailbox).copied(),
            counts.messages.get(mailbox).copied(),
        ))
    }
}

/// Reads every `* STATUS <mailbox> (… UNSEEN <n> … MESSAGES <m> …)` line into per-mailbox
/// [`Counts`].
///
/// Skips lines that are not a `STATUS`, and leaves a mailbox out of a map whose attribute its
/// `STATUS` line does not carry — a server may return a subset, and a missing count must stay
/// missing rather than becoming a zero. The attribute list is read as pairs, so each is found
/// wherever it sits among `UIDNEXT`/`UIDVALIDITY`.
pub(crate) fn parse_status_counts(lines: &[Vec<u8>]) -> Counts {
    let mut counts = Counts::default();
    for line in lines {
        let Ok(items) = items_of(line) else {
            continue;
        };
        // `STATUS <mailbox> (<attr> <value> …)`
        let [keyword, mailbox, attributes, ..] = items.as_slice() else {
            continue;
        };
        if !keyword
            .as_atom()
            .is_some_and(|atom| atom.eq_ignore_ascii_case("STATUS"))
        {
            continue;
        }
        let (Some(name), Some(attributes)) = (mailbox.as_nstring(), attributes.as_list()) else {
            continue;
        };
        if let Some(count) = attribute_of(attributes, "UNSEEN") {
            counts.unseen.insert(name.clone(), count);
        }
        if let Some(count) = attribute_of(attributes, "MESSAGES") {
            counts.messages.insert(name, count);
        }
    }
    counts
}

/// The numeric value of `attribute` in a `STATUS` attribute list, or `None` when the server
/// did not return it.
fn attribute_of(attributes: &[Item], attribute: &str) -> Option<u32> {
    let (pairs, _) = attributes.as_chunks::<2>();
    pairs
        .iter()
        .find(|[name, _]| {
            name.as_atom()
                .is_some_and(|atom| atom.eq_ignore_ascii_case(attribute))
        })
        .and_then(|[_, value]| value.as_atom())
        .and_then(|value| value.parse().ok())
}

/// Fills in every listed mailbox's counts with one `STATUS` each — the fallback
/// for a server without `LIST-STATUS`.
///
/// `\Noselect` and `\NonExistent` rows are skipped (they are hierarchy nodes, and `STATUS` on one
/// is an error, not a zero), and a mailbox the server *refuses* (`NO`/`BAD`) is left uncounted
/// rather than failing the whole folder list — one unreadable folder must not cost the
/// user every other folder's badge. Probing stops at [`MAX_STATUS_PROBES`].
///
/// A transport failure does propagate: every further probe would be issued down a dead
/// connection, and returning what was collected so far would report a half-counted
/// folder list as a complete one.
///
/// # Errors
///
/// [`ImapError::Io`](crate::error::ImapError::Io) or another non-refusal failure of a
/// `STATUS` command.
pub(crate) async fn counts_by_probing<S>(
    connection: &mut Connection<S>,
    rows: &[ListRow],
) -> ImapResult<Counts>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let mut counts = Counts::default();
    for row in rows
        .iter()
        .filter(|row| !is_hierarchy_level(&row.attributes))
        .take(MAX_STATUS_PROBES)
    {
        match connection.status_counts(&row.name).await {
            Ok((unseen, messages)) => {
                if let Some(count) = unseen {
                    counts.unseen.insert(row.name.clone(), count);
                }
                if let Some(count) = messages {
                    counts.messages.insert(row.name.clone(), count);
                }
            }
            Err(ImapError::No(_) | ImapError::Bad(_)) => {}
            Err(other) => return Err(other),
        }
    }
    Ok(counts)
}

#[cfg(test)]
#[path = "unseen_tests.rs"]
mod tests;
