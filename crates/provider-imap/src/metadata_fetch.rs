//! Fetching the list-level metadata of messages: two commands, because one item is costly.
//!
//! `BODYSTRUCTURE` answers one question here, whether a message carries a download, and some
//! servers build it by reading the whole message: Yahoo spends about 25 ms a message on it,
//! even on a single-part one, against under 3 ms for everything else in [`fetch_items`]
//! together. A message whose top-level headers say it is one text body
//! ([`engine_mime::is_single_text_body`]) cannot carry one, so the first command asks for
//! those headers, and the second ([`STRUCTURE_ITEMS`]) asks for `BODYSTRUCTURE` only for the
//! rows the headers left open (`has_attachment` of `None`).
//!
//! That second command is shared out over spare connections when the pool has some
//! ([`spare_helpers`], [`settle_across`]): Yahoo answers it about three times as fast over four
//! sessions as over one. A spare connection is one nobody is waiting for, so the sharing never
//! holds up another folder's pass.

use std::{collections::BTreeSet, sync::Arc};

use engine_provider::MessageDetail;
use futures_util::future::{join, join_all};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::{
    error::{ImapError, ImapResult},
    parse::FetchRow,
    pool::ImapPool,
    pool_lease::PooledConnection,
    sync::uid_set_spec,
    transport::Connection,
};

/// The most spare connections one pass borrows to share a structure fetch. Yahoo's throughput
/// stops growing at three or four sessions in all.
const MAX_HELPERS: usize = 3;

/// The fewest rows worth a connection of their own: below this a share costs more in its
/// round trip than it saves.
const MIN_SHARE: usize = 20;

/// The full metadata `FETCH` items, all peek-safe (none sets `\Seen`).
///
/// The header section carries `References`, which `ENVELOPE` omits (RFC 9051 §7.5.2) and
/// local threading needs, the three that state the message's importance (`Importance::HEADERS`:
/// `Importance`, RFC 2156 §5.3, `X-MSMail-Priority` and `X-Priority`), and the two that decide
/// whether `BODYSTRUCTURE` is needed.
/// The peek form is required so the read does not set `\Seen`; the server echoes it back
/// without `.PEEK`.
const FULL_ITEMS: &str = concat!(
    "UID FLAGS INTERNALDATE RFC822.SIZE ENVELOPE ",
    "BODY.PEEK[HEADER.FIELDS (REFERENCES IMPORTANCE X-MSMAIL-PRIORITY X-PRIORITY ",
    "CONTENT-TYPE CONTENT-DISPOSITION)]"
);

/// The items for [`MessageDetail::Identity`]: what identifies a message and its state, with the
/// `Message-ID` taken from the header section because `ENVELOPE` would bring the subject and
/// every address along. No `BODYSTRUCTURE` follows, so no row is open.
const IDENTITY_ITEMS: &str =
    "UID FLAGS INTERNALDATE RFC822.SIZE BODY.PEEK[HEADER.FIELDS (MESSAGE-ID)]";

/// The metadata `FETCH` items a listing at `detail` asks for: the one place the item list is
/// decided, for every pass (snapshot, backfill, delta, resync, Gmail).
pub(crate) const fn fetch_items(detail: MessageDetail) -> &'static str {
    match detail {
        MessageDetail::Identity => IDENTITY_ITEMS,
        _ => FULL_ITEMS,
    }
}

/// The second command's items, for the rows [`FETCH_ITEMS`] left open.
pub(crate) const STRUCTURE_ITEMS: &str = "UID BODYSTRUCTURE";

/// The most UIDs one [`STRUCTURE_ITEMS`] command names: about 5.5 KB of set at worst, under the
/// 8192-octet command line RFC 7162 §4 asks a client to stay within.
pub(crate) const STRUCTURE_BATCH: usize = 500;

impl<S: AsyncRead + AsyncWrite + Unpin + Send> Connection<S> {
    /// `UID FETCH <set>` of [`fetch_items`], with every row's attachment flag settled.
    pub(crate) async fn uid_fetch_metadata(
        &mut self,
        set: &str,
        detail: MessageDetail,
    ) -> ImapResult<Vec<FetchRow>> {
        let mut rows = self.uid_fetch(set, fetch_items(detail)).await?;
        self.settle_attachments(&mut rows, detail).await?;
        Ok(rows)
    }

    /// [`uid_fetch_metadata`](Self::uid_fetch_metadata) of `sets`, a set the server refuses asked
    /// for one message at a time ([`crate::withheld`]). `read` is what it answered for before.
    pub(crate) async fn uid_fetch_metadata_sets(
        &mut self,
        sets: &[String],
        read: &BTreeSet<u32>,
        detail: MessageDetail,
    ) -> ImapResult<Vec<FetchRow>> {
        let items = fetch_items(detail);
        let mut rows = Vec::new();
        for set in sets {
            rows.extend(match self.uid_fetch(set, items).await {
                Err(ImapError::No(refusal)) => {
                    self.uid_fetch_rest(set, items, read, refusal).await?
                }
                answer => answer?,
            });
        }
        self.settle_attachments(&mut rows, detail).await?;
        Ok(rows)
    }

    /// Settles the attachment flag of each row that [`needs_structure`], with a
    /// `UID FETCH` of [`STRUCTURE_ITEMS`] per [`STRUCTURE_BATCH`] of those rows. A row
    /// the server returns no structure for (expunged meanwhile, or refused) keeps `None`.
    pub(crate) async fn settle_attachments(
        &mut self,
        rows: &mut [FetchRow],
        detail: MessageDetail,
    ) -> ImapResult<()> {
        let open: Vec<u32> = rows
            .iter()
            .filter(|row| needs_structure(row, detail))
            .map(|row| row.uid)
            .collect();
        let per_set = self.negotiated.within_message_limit(STRUCTURE_BATCH);
        for answer in fetch_structures(self, &open, per_set).await? {
            let Some(found) = answer.has_attachment else {
                continue;
            };
            if let Some(row) = rows
                .iter_mut()
                .find(|row| row.uid == answer.uid && needs_structure(row, detail))
            {
                row.has_attachment = Some(found);
            }
        }
        Ok(())
    }
}

/// Whether `row` is a solicited metadata row whose headers left the attachment flag open.
/// A row that is not a message is an unsolicited flag update. [`MessageDetail::Identity`]
/// promises no attachment flag, so it leaves none open.
pub(crate) fn needs_structure(row: &FetchRow, detail: MessageDetail) -> bool {
    detail != MessageDetail::Identity && row.has_attachment.is_none() && row.is_message()
}

/// Spare connections, at most one for every [`MIN_SHARE`] of `open` rows, each with `mailbox`
/// open at `uid_validity`. Only what the pool has free right now; none for a pass without a pool.
///
/// Asked for at once rather than in turn: a connection the pool has to dial signs in first,
/// which on Yahoo takes about a second and a half, and the structure fetch waits for the last.
pub(crate) async fn spare_helpers<S>(
    pool: Option<&Arc<ImapPool<S>>>,
    mailbox: &str,
    uid_validity: u32,
    open: usize,
) -> Vec<PooledConnection<S>>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + Sync + 'static,
{
    let Some(pool) = pool else {
        return Vec::new();
    };
    let wanted = (open / MIN_SHARE).saturating_sub(1).min(MAX_HELPERS);
    let helpers = (0..wanted).map(|_| async {
        let mut helper = pool.try_acquire_for(mailbox).await?;
        if helper.open_validity(mailbox) != Some(uid_validity) {
            match helper.examine(mailbox).await {
                Ok(select) if select.uid_validity == uid_validity => {}
                Ok(_) => return None,
                Err(_) => {
                    helper.discard();
                    return None;
                }
            }
        }
        Some(helper)
    });
    join_all(helpers).await.into_iter().flatten().collect()
}

/// Settles `open` with one [`STRUCTURE_ITEMS`] fetch per connection, `conn` and each of
/// `helpers` asking for an equal share at once. A helper that fails is discarded and its share
/// asked again on `conn`. Returns the settled rows; a row the server returned no structure for
/// stays in `open`.
pub(crate) async fn settle_across<S>(
    conn: &mut Connection<S>,
    helpers: Vec<PooledConnection<S>>,
    open: &mut Vec<FetchRow>,
) -> ImapResult<Vec<FetchRow>>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let mut uids: Vec<u32> = open.iter().map(|row| row.uid).collect();
    uids.sort_unstable();
    uids.dedup();
    let per_set = conn.negotiated.within_message_limit(STRUCTURE_BATCH);
    let share = uids.len().div_ceil(helpers.len() + 1).max(1);
    let mut shares = uids.chunks(share);
    let own = shares.next().unwrap_or_default();
    let others = helpers
        .into_iter()
        .zip(shares)
        .map(|(mut helper, share)| async move {
            let answer = fetch_structures(&mut helper, share, per_set).await;
            (helper, share, answer)
        });
    let (own_answer, others) = join(fetch_structures(conn, own, per_set), join_all(others)).await;
    let mut answers = own_answer?;
    let mut retry: Vec<u32> = Vec::new();
    for (helper, share, answer) in others {
        if let Ok(rows) = answer {
            answers.extend(rows);
        } else {
            helper.discard();
            retry.extend_from_slice(share);
        }
    }
    answers.extend(fetch_structures(conn, &retry, per_set).await?);
    Ok(answers
        .iter()
        .filter_map(|answer| take_settled(open, answer))
        .collect())
}

/// Takes the row in `open` that `answer`, a [`STRUCTURE_ITEMS`] row, settles, with its flag
/// set. `None` for a row that carries no structure (an unsolicited flag update) or names no
/// open row.
pub(crate) fn take_settled(open: &mut Vec<FetchRow>, answer: &FetchRow) -> Option<FetchRow> {
    let has_attachment = answer.has_attachment?;
    let index = open.iter().position(|row| row.uid == answer.uid)?;
    let mut row = open.swap_remove(index);
    row.has_attachment = Some(has_attachment);
    Some(row)
}

/// The structures of `uids`, one [`STRUCTURE_ITEMS`] command per `per_set` of them. A set the
/// server refuses is asked for one message at a time, their headers being the others it answered
/// ([`crate::withheld`]).
async fn fetch_structures<S>(
    conn: &mut Connection<S>,
    uids: &[u32],
    per_set: usize,
) -> ImapResult<Vec<FetchRow>>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let uids: BTreeSet<u32> = uids.iter().copied().collect();
    let uids: Vec<u32> = uids.into_iter().collect();
    let mut answers = Vec::new();
    for uids in uids.chunks(per_set.max(1)) {
        let set = uid_set_spec(uids);
        answers.extend(match conn.uid_fetch(&set, STRUCTURE_ITEMS).await {
            Err(ImapError::No(refusal)) => {
                let uids = uids.iter().copied();
                conn.uid_fetch_each(uids, STRUCTURE_ITEMS, true, refusal)
                    .await?
            }
            answer => answer?,
        });
    }
    Ok(answers)
}

#[cfg(test)]
#[path = "metadata_fetch_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "metadata_spread_tests.rs"]
mod spread_tests;
