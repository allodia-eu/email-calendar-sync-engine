//! How a streamed scan of a folder's groups checkpoints them, and what its last chunk claims.
//!
//! Split from [`crate::stream`], which fetches: a scan reads the same rows whether it is a first
//! backfill, the rest of an interrupted one or a widening's band, and only what it may conclude
//! differs.

use engine_core::{ids::ProviderKey, mail::Message, sync::SyncState};
use engine_provider::{EmailChunk, ListedAfter};

use crate::{cursor::MailboxCursor, whole::Proof};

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
        /// One past the highest UID this session reads.
        until: u32,
    },
    /// A widening's band: each group checkpoints the band watermark, and the last advances to
    /// the delta cursor the band kept (`crate::band`).
    Band {
        /// The delta cursor, with no band in it.
        kept: MailboxCursor,
        /// Whether the band's listing came short.
        is_short: bool,
    },
}

impl Completion {
    pub(crate) fn reconciles(self) -> bool {
        matches!(self, Self::Backfill { is_fresh: true, .. })
    }

    /// One past the highest UID of the scan.
    pub(crate) fn extent(self) -> u32 {
        match self {
            Self::Backfill { until, .. } => until,
            Self::Band { kept, .. } => kept.uid_next,
        }
    }

    /// The position after everything from `low` up. `untold` is the lowest UID above it that gave
    /// nothing and may be a message all the same
    /// ([`Held::untold`](crate::unanswered::Held::untold)): the position is then not past it, so
    /// the delta after the backfill fetches from there on.
    pub(crate) fn checkpoint(self, low: u32, untold: Option<u32>) -> SyncState {
        match self {
            Self::Backfill { frontier, .. } => MailboxCursor {
                backfill_low: Some(low),
                uid_next: untold.map_or(frontier.uid_next, |uid| uid.min(frontier.uid_next)),
                ..frontier
            },
            Self::Band { kept, is_short } => MailboxCursor {
                band_low: Some(low),
                ..after_band(kept, is_short)
            },
        }
        .encode()
    }

    /// The same scan, once it is known whether its listing `is_short` after all.
    pub(crate) fn told(self, is_short: bool) -> Self {
        match self {
            Self::Band { kept, .. } => Self::Band { kept, is_short },
            backfill @ Self::Backfill { .. } => backfill,
        }
    }

    /// The chunk that ends the scan, `listed` being every message the folder holds, for a scan
    /// that [`reconciles`](Self::reconciles).
    ///
    /// A resumed backfill is the rest of a listing whose start an earlier pass read, so it cannot
    /// say which messages are gone. Nor can a backfill whose listing has no proof. The pass after
    /// it does ([`MailboxCursor::reconciled`]). A message may then have gone untold and unfetched,
    /// which the cursor says ([`MailboxCursor::lost`]).
    pub(crate) fn end(
        self,
        changed: Vec<Message>,
        listed: Option<(Vec<ProviderKey>, Option<Proof>)>,
        untold: Option<u32>,
        total: Option<usize>,
    ) -> EmailChunk {
        let additive = |changed, cursor: MailboxCursor| {
            EmailChunk::additive(changed, Vec::new(), total, cursor.encode())
        };
        match self {
            Self::Backfill {
                frontier, is_fresh, ..
            } => {
                if let Some((present, Some(proof))) = listed.filter(|_| is_fresh) {
                    let cursor = proof.settled(frontier).encode();
                    return proof.last_chunk(changed, present, total, cursor);
                }
                let last = MailboxCursor {
                    lost: is_fresh || untold.is_some(),
                    ..frontier
                };
                additive(changed, last).with_unproven(if frontier.lost {
                    ListedAfter::LostCheckpoint
                } else {
                    ListedAfter::NoCheckpoint
                })
            }
            Self::Band { kept, is_short } => additive(changed, after_band(kept, is_short)),
        }
    }
}

/// `kept` after a band. A message of one that came short is a message no delta will fetch either.
fn after_band(kept: MailboxCursor, is_short: bool) -> MailboxCursor {
    MailboxCursor {
        reconciled: kept.reconciled && !is_short,
        lost: kept.lost || is_short,
        ..kept
    }
}
