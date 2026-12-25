//! How a streamed scan of a folder's groups checkpoints them, and what its last chunk claims.
//!
//! Split from [`crate::stream`], which fetches: a scan reads the same rows whether it is a first
//! backfill, the rest of an interrupted one or a widening's band, and only what it may conclude
//! differs.

use engine_core::{ids::ProviderKey, mail::Message, sync::SyncState};
use engine_provider::{EmailChunk, ListedAfter};

use crate::{cursor::MailboxCursor, whole::Proof};

/// How a [`backfill_scan`](crate::stream_scan::backfill_scan) checkpoints its groups and what its
/// last chunk advances to.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Completion {
    /// A cold backfill: each group checkpoints `backfill_low`, and the last advances to the
    /// `frontier`, reconciling when the pass started fresh.
    Backfill {
        /// The cursor the backfill completes on.
        frontier: MailboxCursor,
        /// Whether the pass sees the whole window this session, and so may reconcile.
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
    /// The position after everything from `low` up.
    pub(crate) fn checkpoint(self, low: u32) -> SyncState {
        match self {
            Self::Backfill { frontier, .. } => MailboxCursor {
                backfill_low: Some(low),
                ..frontier
            },
            Self::Band { kept } => MailboxCursor {
                band_low: Some(low),
                ..kept
            },
        }
        .encode()
    }

    /// The chunk that ends the scan, `present` being every message the folder holds.
    ///
    /// A resumed backfill is the rest of a listing whose start an earlier pass read, so it cannot
    /// say which messages are gone, and nor can one without a `proof`. The pass after it does
    /// ([`MailboxCursor::reconciled`]).
    pub(crate) fn end(
        self,
        changed: Vec<Message>,
        present: Vec<ProviderKey>,
        proof: Option<Proof>,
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
                if let Some(proof) = proof.filter(|_| is_fresh) {
                    let cursor = proof.settled(last).encode();
                    return proof.last_chunk(changed, present, total, cursor);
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
