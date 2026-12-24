//! How a streamed scan of a folder's groups checkpoints them, and what its last chunk claims.
//!
//! Split from [`crate::stream`], which fetches: a scan reads the same rows whether it is a first
//! backfill, the rest of an interrupted one or a widening's band, and only what it may conclude
//! differs.

use engine_core::{ids::ProviderKey, mail::Message, sync::SyncState};
use engine_provider::{EmailChunk, ListedAfter};

use crate::cursor::MailboxCursor;

/// How a [`backfill_scan`](crate::stream::backfill_scan) checkpoints its groups and what its last
/// chunk advances to.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Completion {
    /// A cold backfill: each group checkpoints `backfill_low`, and the last advances to the
    /// `frontier`, reconciling when the pass started fresh.
    Backfill {
        /// The cursor the backfill completes on.
        frontier: MailboxCursor,
        /// Whether the pass saw the whole window this session, and so reconciles.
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
    pub(crate) fn reconciles(self) -> bool {
        matches!(self, Self::Backfill { is_fresh: true, .. })
    }

    pub(crate) fn checkpoint(self, low: u32) -> SyncState {
        match self {
            Self::Backfill { frontier, .. } => MailboxCursor {
                backfill_low: Some(low),
                reconciled: false,
                ..frontier
            },
            Self::Band { kept } => MailboxCursor {
                band_low: Some(low),
                ..kept
            },
        }
        .encode()
    }

    /// The chunk that ends the scan, `present` being every message the folder holds, for a scan
    /// that [`reconciles`](Self::reconciles) and could tell.
    ///
    /// A resumed backfill is the rest of a listing whose start an earlier pass read, so it cannot
    /// say which messages are gone. Nor can a backfill whose server did not say which it holds. The
    /// pass after it does ([`MailboxCursor::reconciled`]).
    pub(crate) fn end(
        self,
        changed: Vec<Message>,
        present: Option<Vec<ProviderKey>>,
        total: Option<usize>,
    ) -> EmailChunk {
        let additive = |changed, cursor: MailboxCursor| {
            EmailChunk::additive(changed, Vec::new(), total, cursor.encode())
        };
        match self {
            Self::Backfill { frontier, is_fresh } => {
                let present = present.filter(|_| is_fresh);
                let last = MailboxCursor {
                    lost: false,
                    reconciled: present.is_some(),
                    ..frontier
                };
                if let Some(present) = present {
                    return EmailChunk::reconcile_last(changed, present, total, last.encode());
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
