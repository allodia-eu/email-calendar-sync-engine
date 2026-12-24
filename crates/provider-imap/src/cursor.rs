//! The per-mailbox IMAP sync cursor, opaque to the engine.
//!
//! IMAP sync state is per mailbox: the `(UIDVALIDITY, UIDNEXT)` pair (RFC 9051
//! §2.3.1), plus an optional `HIGHESTMODSEQ` (RFC 7162) whenever `SELECT` reports one,
//! which a QRESYNC server does and Yahoo does without it. A change in `UIDVALIDITY` means the
//! server renumbered the UID space, so every prior key is invalid and the next pass
//! backfills the folder afresh ([`crate::stream`], which reads that off the decoded cursor). The
//! `HIGHESTMODSEQ`, when present, is the baseline a QRESYNC delta passes to
//! `CHANGEDSINCE`/`VANISHED` to reconcile flag changes and expunges incrementally
//! ([`crate::qresync`]); a cursor written before QRESYNC support (no `;m`) decodes
//! with `None`, and on a QRESYNC session its folder is read afresh once, which records one. Without
//! QRESYNC, a reported `HIGHESTMODSEQ` lets an unchanged folder be skipped, but only after a pass
//! that wrote `;r` ([`crate::resync`]).

use engine_core::sync::SyncState;

/// The version of the sync this adapter runs, recorded in every cursor it writes.
///
/// - `2`: `;r` says that the folder was counted ([`crate::whole`]).
/// - `1`: `;r` says only that a pass ended. A delta with QRESYNC wrote it without listing the
///   folder, whatever the cursor before it said, so the store may hold mail expunged long ago. The
///   position holds: such a cursor is continued without its `;r` ([`MailboxCursor::current`]), so
///   the next delta lists the folder.
/// - None: a sync-depth window above a server's `MESSAGELIMIT` was cut to its newest messages, and
///   a delta without QRESYNC read new arrivals only. Such a cursor is read as no cursor.
pub(crate) const CURSOR_VERSION: u32 = 2;

/// The oldest version whose position holds. Raise it to [`CURSOR_VERSION`] when a sync fix leaves
/// stored mail that only a fresh sync corrects: mail an older sync never fetched, or state it never
/// read. Every folder is then synced afresh once.
const CONTINUED_VERSION: u32 = 1;

/// The decoded per-mailbox cursor: the UID space identity, the next-UID watermark
/// new arrivals are fetched above, the `HIGHESTMODSEQ` baseline for a QRESYNC
/// delta, and — while a cold backfill is still descending — the lowest UID synced
/// so far, so a killed backfill resumes below it instead of restarting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MailboxCursor {
    /// `UIDVALIDITY` — a change invalidates every prior key.
    pub uid_validity: u32,
    /// `UIDNEXT` frontier — new arrivals are fetched at or above it. Captured at the
    /// start of a backfill (so mail arriving during the backfill is caught by the
    /// first delta afterwards) and advanced by each delta.
    pub uid_next: u32,
    /// `HIGHESTMODSEQ` at the end of the last pass (RFC 7162) — the `CHANGEDSINCE`
    /// baseline a QRESYNC delta reconciles flag/expunge changes against, and without
    /// QRESYNC the value an unchanged folder is recognised by. `None` when `SELECT`
    /// reported none or the cursor predates QRESYNC support.
    pub highest_modseq: Option<u64>,
    /// **Backfill watermark:** the lowest UID committed so far by an in-progress cold
    /// backfill. `Some(low)` means the backfill is still descending and the next pass
    /// resumes below `low`; `None` means the backfill is complete (steady state), so a
    /// pass is a delta above [`uid_next`](Self::uid_next). This is what makes a cold
    /// sync killed mid-flight resume from where it stopped (`store-and-sync.md`).
    pub backfill_low: Option<u32>,
    /// Whether the pass that wrote this cursor left the folder reconciled: every stored
    /// message's flags read and every message the server no longer holds tombstoned. Only
    /// such a cursor lets an unchanged folder be skipped ([`crate::resync::unchanged`]), or a
    /// QRESYNC delta stand on what vanished since ([`crate::qresync`]). A resumed backfill
    /// completes without reconciling, so the pass after it lists the folder once more.
    pub reconciled: bool,
    /// The [`CURSOR_VERSION`] of the sync that wrote this cursor; `0` before there was one. One
    /// written now has today's, whatever this says.
    pub version: u32,
    /// **Band watermark:** while a widening's band is still descending, the lowest UID it has
    /// committed, so a band the caller resumes continues below it (`crate::band`). `None` once the
    /// band has ended, or when none ran. Whose band it is, is the caller's to know
    /// (`Widening::resumes`), so the watermark names no band of its own.
    pub band_low: Option<u32>,
    /// Beside [`backfill_low`](Self::backfill_low), whether the backfill in progress replaced a
    /// cursor that could not be continued ([`CURSOR_VERSION`]), so what was expunged since that
    /// one may be in no pass. Without it, that the folder may hold a message no pass delivered:
    /// its last one could not count the folder ([`crate::whole`]). The first listing that is whole
    /// then has the folder backfilled afresh ([`crate::stream`]).
    pub lost: bool,
}

impl MailboxCursor {
    /// Encodes the cursor as an opaque [`SyncState`]: `v<validity>;n<next>;g<version>`, then
    /// an optional `;m<modseq>` (`HIGHESTMODSEQ` baseline), `;r` when
    /// [`reconciled`](Self::reconciled), `;x` when [`lost`](Self::lost), an optional `;b<low>`
    /// (in-progress backfill watermark), and an optional `;w<low>` (in-progress band watermark), in
    /// that order.
    pub(crate) fn encode(self) -> SyncState {
        use core::fmt::Write as _;

        let mut s = format!(
            "v{};n{};g{}",
            self.uid_validity, self.uid_next, CURSOR_VERSION
        );
        if let Some(modseq) = self.highest_modseq {
            let _ = write!(s, ";m{modseq}");
        }
        if self.reconciled {
            s.push_str(";r");
        }
        if self.lost {
            s.push_str(";x");
        }
        if let Some(low) = self.backfill_low {
            let _ = write!(s, ";b{low}");
        }
        if let Some(low) = self.band_low {
            let _ = write!(s, ";w{low}");
        }
        SyncState::new(s)
    }

    /// Decodes a [`SyncState`] this adapter wrote; `None` for any other shape
    /// (treated as "no prior cursor" → snapshot). Suffixes `;g`, `;m`, `;r`, `;x` and `;b`
    /// are each optional and independent, so an older cursor still decodes.
    pub(crate) fn decode(state: &SyncState) -> Option<Self> {
        let rest = state.as_str().strip_prefix('v')?;
        // `;w<low>` is always the last suffix when present.
        let (rest, band_low) = match rest.split_once(";w") {
            Some((head, low)) => (head, Some(low.parse().ok()?)),
            None => (rest, None),
        };
        let (validity, rest) = rest.split_once(";n")?;
        // Split off `;b<low>` first (it is always the last suffix), then `;m<modseq>`.
        let (rest, backfill_low) = match rest.split_once(";b") {
            Some((head, low)) => (head, Some(low.parse().ok()?)),
            None => (rest, None),
        };
        let (rest, lost) = match rest.strip_suffix(";x") {
            Some(head) => (head, true),
            None => (rest, false),
        };
        let (rest, reconciled) = match rest.strip_suffix(";r") {
            Some(head) => (head, true),
            None => (rest, false),
        };
        let (rest, highest_modseq) = match rest.split_once(";m") {
            Some((head, modseq)) => (head, Some(modseq.parse().ok()?)),
            None => (rest, None),
        };
        let (next, version) = match rest.split_once(";g") {
            Some((next, version)) => (next, version.parse().ok()?),
            None => (rest, 0),
        };
        Some(Self {
            uid_validity: validity.parse().ok()?,
            uid_next: next.parse().ok()?,
            highest_modseq,
            backfill_low,
            reconciled,
            version,
            band_low,
            lost,
        })
    }

    /// The prior cursor a pass continues from: `state` decoded, without a `;r` that an older sync
    /// wrote uncounted. `None` where that sync's position does not hold either, and the folder is
    /// synced as though for the first time ([`CURSOR_VERSION`]).
    pub(crate) fn current(state: &SyncState) -> Option<Self> {
        let cursor = Self::decode(state).filter(|cursor| cursor.version >= CONTINUED_VERSION)?;
        Some(Self {
            reconciled: cursor.reconciled && !cursor.is_uncounted(),
            ..cursor
        })
    }

    /// Whether a sync wrote this cursor that counted no folder.
    pub(crate) fn is_uncounted(&self) -> bool {
        self.version < CURSOR_VERSION
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_roundtrips_through_an_opaque_state() {
        let cursor = MailboxCursor {
            uid_validity: 1_234_567_890,
            uid_next: 42,
            highest_modseq: None,
            backfill_low: None,
            reconciled: false,
            version: CURSOR_VERSION,
            band_low: None,
            lost: false,
        };
        let state = cursor.encode();
        assert_eq!(state.as_str(), "v1234567890;n42;g2");
        assert_eq!(MailboxCursor::decode(&state), Some(cursor));
    }

    #[test]
    fn a_qresync_cursor_roundtrips_with_its_modseq() {
        let cursor = MailboxCursor {
            uid_validity: 1000,
            uid_next: 42,
            highest_modseq: Some(9_223_372_036_854_775_807), // a u63 MODSEQ ceiling
            backfill_low: None,
            reconciled: false,
            version: CURSOR_VERSION,
            band_low: None,
            lost: false,
        };
        let state = cursor.encode();
        assert_eq!(state.as_str(), "v1000;n42;g2;m9223372036854775807");
        assert_eq!(MailboxCursor::decode(&state), Some(cursor));
    }

    #[test]
    fn a_backfill_cursor_roundtrips_with_its_watermark() {
        // A mid-backfill cursor carries the lowest UID synced so far, with and without
        // a QRESYNC modseq; a resume reads it to continue below the watermark.
        let cursor = MailboxCursor {
            uid_validity: 1000,
            uid_next: 500,
            highest_modseq: Some(77),
            backfill_low: Some(120),
            reconciled: false,
            version: CURSOR_VERSION,
            band_low: None,
            lost: false,
        };
        let state = cursor.encode();
        assert_eq!(state.as_str(), "v1000;n500;g2;m77;b120");
        assert_eq!(MailboxCursor::decode(&state), Some(cursor));

        let no_modseq = MailboxCursor {
            uid_validity: 1000,
            uid_next: 500,
            highest_modseq: None,
            backfill_low: Some(120),
            reconciled: false,
            version: CURSOR_VERSION,
            band_low: None,
            lost: false,
        };
        let state = no_modseq.encode();
        assert_eq!(state.as_str(), "v1000;n500;g2;b120");
        assert_eq!(MailboxCursor::decode(&state), Some(no_modseq));
    }

    #[test]
    fn a_backfill_that_replaced_a_cursor_roundtrips() {
        for text in ["v7;n9;g2;m41;x;b6", "v7;n9;g2;x;b6"] {
            let cursor = MailboxCursor::decode(&SyncState::new(text)).unwrap();
            assert!(cursor.lost && cursor.backfill_low == Some(6));
            assert_eq!(cursor.encode().as_str(), text);
        }
    }

    #[test]
    fn a_reconciled_cursor_roundtrips_and_an_older_one_is_not_reconciled() {
        let cursor = MailboxCursor {
            uid_validity: 1000,
            uid_next: 42,
            highest_modseq: Some(7),
            backfill_low: Some(9),
            reconciled: true,
            version: CURSOR_VERSION,
            band_low: None,
            lost: false,
        };
        let state = cursor.encode();
        assert_eq!(state.as_str(), "v1000;n42;g2;m7;r;b9");
        assert_eq!(MailboxCursor::decode(&state), Some(cursor));
        // What an engine before the marker wrote on Yahoo, whose plain SELECT reports a
        // HIGHESTMODSEQ: it decodes, and does not claim a reconcile it may not have done.
        let older = MailboxCursor::decode(&SyncState::new("v1000;n42;m7")).unwrap();
        assert!(!older.reconciled);
    }

    #[test]
    fn a_cursor_from_an_older_sync_is_not_continued_from() {
        // Written before the version existed: it decodes, but a pass syncs the folder afresh.
        let older = SyncState::new("v1000;n42;m7;r");
        assert_eq!(MailboxCursor::decode(&older).unwrap().version, 0);
        assert_eq!(MailboxCursor::current(&older), None);
        let now = SyncState::new(format!("v1000;n42;g{CURSOR_VERSION};m7;r"));
        assert_eq!(MailboxCursor::current(&now).unwrap().uid_next, 42);
        assert_eq!(MailboxCursor::decode(&SyncState::new("v1000;n42;gx")), None);
    }

    /// Its position holds, its `;r` does not, and what is written from it is of this version.
    #[test]
    fn a_cursor_from_a_sync_that_counted_nothing_keeps_its_position() {
        for (older, kept) in [
            ("v1000;n42;g1;m7;r", "v1000;n42;g2;m7"),
            ("v1000;n42;g1;r", "v1000;n42;g2"),
            ("v1000;n42;g1;m7", "v1000;n42;g2;m7"),
            ("v1000;n42;g1;m7;b9", "v1000;n42;g2;m7;b9"),
            ("v1000;n42;g1;m7;x;b9", "v1000;n42;g2;m7;x;b9"),
            ("v1000;n42;g1;m7;r;w9", "v1000;n42;g2;m7;w9"),
        ] {
            let cursor = MailboxCursor::current(&SyncState::new(older)).unwrap();
            assert!(cursor.is_uncounted() && !cursor.reconciled, "{older}");
            assert_eq!(cursor.encode().as_str(), kept);
        }
    }

    #[test]
    fn a_band_cursor_roundtrips_with_its_watermark() {
        let cursor = MailboxCursor {
            uid_validity: 1000,
            uid_next: 500,
            highest_modseq: Some(77),
            backfill_low: None,
            reconciled: true,
            version: CURSOR_VERSION,
            band_low: Some(120),
            lost: false,
        };
        let state = cursor.encode();
        assert_eq!(state.as_str(), "v1000;n500;g2;m77;r;w120");
        assert_eq!(MailboxCursor::decode(&state), Some(cursor));
        assert_eq!(
            MailboxCursor::decode(&SyncState::new("v1000;n500;wx")),
            None
        );
    }

    #[test]
    fn a_pre_qresync_cursor_decodes_with_no_modseq() {
        // A cursor written before QRESYNC support has no `;m`; it must still decode,
        // with `highest_modseq: None`, so the upgrade is seamless.
        let decoded = MailboxCursor::decode(&SyncState::new("v1000;n42")).unwrap();
        assert_eq!(decoded.uid_next, 42);
        assert_eq!(decoded.highest_modseq, None);
        assert_eq!(decoded.backfill_low, None);
    }

    #[test]
    fn a_foreign_or_garbage_state_decodes_to_none() {
        // A JMAP-style state string is not ours → treated as no cursor (snapshot).
        assert_eq!(MailboxCursor::decode(&SyncState::new("jmap-state-7")), None);
        assert_eq!(MailboxCursor::decode(&SyncState::new("v1")), None);
        assert_eq!(MailboxCursor::decode(&SyncState::new("vx;ny")), None);
        // A non-numeric modseq is garbage, not "no modseq".
        assert_eq!(MailboxCursor::decode(&SyncState::new("v1000;n42;mx")), None);
        // A non-numeric backfill watermark is likewise garbage.
        assert_eq!(MailboxCursor::decode(&SyncState::new("v1000;n42;bx")), None);
    }
}
