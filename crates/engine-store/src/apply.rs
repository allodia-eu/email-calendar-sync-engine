//! The atomic apply batch and the precomputed derived rows it carries.
//!
//! `apply_sync_update` commits exactly one transaction for one scope, gated by a
//! lease token (`store-and-sync.md`). Everything it writes is bundled here so the
//! all-or-nothing set is self-documenting: normalized objects, precomputed
//! full-text, structured-filter, and occurrence rows, pending-op reconciliations,
//! and the next cursor.
//!
//! The store is mechanical — it never computes the derived rows. Recurrence
//! expansion and text/structured extraction run in pure engine code *before* the
//! call: the full-text and structured rows come from
//! [`engine_core::search_index`] (re-exported below and assembled with
//! [`DerivedWrite::push_mail`]/[`DerivedWrite::push_event`]), and the occurrence
//! rows from the recurrence layer's expansion. This keeps the write transaction
//! short (no expansion under lock).

// The full-text and occurrence row types are defined in engine-core, beside the other
// derived rows; they are re-exported here so the store's `DerivedWrite` vocabulary stays
// discoverable in one place.
use std::collections::BTreeMap;

pub use engine_core::search_index::{FtsField, FtsRow, OccurrenceRow};
// The release an occurrence and its scope's window were expanded under; engine-core owns it
// so `ExpansionWindow` can carry it.
pub use engine_core::time::TzdataVersion;
use engine_core::{
    ids::ProviderKey,
    recipient::RecipientObservation,
    search_index::{
        EventIndexRow, EventParticipantRow, EventProjection, MailAddressRow, MailProjection,
        MailRefRow, MailRow, MailStateRow, MailThreadRow, MembershipKind, MembershipRow,
    },
    sync::{SyncObject, SyncState, SyncUpdate},
    time::{Horizon, UtcDateTime},
    version::CollectionTag,
    write::PendingOpId,
};
use serde::{Deserialize, Serialize};

use crate::{lease::BuildId, outbox::PendingOpState};

/// Precomputed derived rows for one scope.
///
/// Written atomically with the objects (inside [`ApplyBatch`]) or alone via
/// maintenance (horizon advance, tzdata change, on-demand body fetch). The store
/// writes these mechanically and never computes them. All rows are keyed by their
/// object's [`ProviderKey`], so replay is idempotent (upsert/replace, not append)
/// and [`Self::removed`] clears every derived kind for a key together.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DerivedWrite {
    /// Full-text rows to upsert.
    pub fts: Vec<FtsRow>,
    /// Expanded calendar occurrences to upsert.
    pub occurrences: Vec<OccurrenceRow>,
    /// Mail rows to upsert.
    pub messages: Vec<MailRow>,
    /// The latest instant a message can have arrived, for those the reader knows one for although
    /// the server gave no arrival that can be read: a widening adds only mail older than what the
    /// store covered ([`Widening::latest_arrival`](engine_core::sync::Widening::latest_arrival)).
    ///
    /// A message **stored for the first time** is dated no later than this. One already held keeps
    /// its date, and an arrival the server gives stands.
    pub arrived_by: Vec<(ProviderKey, UtcDateTime)>,
    /// Keyword-only mail changes: each rewrites its message row's `flags` and replaces that
    /// message's `keyword`-kind memberships, and touches nothing else — no other column, no
    /// full-text document, no address junction, and **not the normalized payload**.
    ///
    /// This is what a provider reporting a mark-read produces, so the write is a row update
    /// rather than a re-fetch and a whole-object replace, and a field the provider never sent
    /// cannot be destroyed by a change that never claimed to carry it.
    pub state_changes: Vec<MailStateRow>,
    /// Thread assignments: each rewrites its message row's `thread_id` and nothing else.
    ///
    /// The derivation pass produces these. It reads payloads to rebuild the reference graph but
    /// has no business rewriting them — the thread id is the only thing it decided.
    pub thread_assignments: Vec<MailThreadRow>,
    /// Message-id graph rows to replace (per object): the ids each message owns and references,
    /// which is what an incremental thread assignment looks a component up through.
    ///
    /// Empty for a provider-threaded message — it is not in the graph, so a `References` header
    /// cannot reach the thread the provider decided
    /// ([`project_refs`](engine_core::search_index::project_refs)).
    pub msgid_refs: Vec<MailRefRow>,
    /// Mail address-junction rows to replace (per object).
    pub addresses: Vec<MailAddressRow>,
    /// Mailbox/keyword/calendar membership rows to replace (per object).
    pub memberships: Vec<MembershipRow>,
    /// Event scalar-index rows to upsert.
    pub event_index: Vec<EventIndexRow>,
    /// Event participant-junction rows to replace (per object).
    pub participants: Vec<EventParticipantRow>,
    /// Object keys whose derived rows (every kind above) must be removed — e.g. on
    /// tombstone, recurrence-rule change, or timezone-data change.
    pub removed: Vec<ProviderKey>,
    /// Event keys whose **occurrence rows alone** must be cleared before the fresh ones are
    /// written.
    ///
    /// The narrow counterpart of [`removed`](DerivedWrite::removed), and what a re-derived
    /// event actually needs. Occurrences are the only derived kind with *many* rows per
    /// object under a compound key, so an event whose start moved — or whose recurrence
    /// shrank — would otherwise keep its old rows beside the new ones and render at both
    /// times. Every other kind is either a single row keyed by the object (upserted, so it
    /// cannot go stale) or a junction already replaced per object, so clearing them too
    /// would be pure churn: a cold snapshot of 5,000 events would issue tens of thousands of
    /// DELETEs against rows that are about to be rewritten anyway.
    pub reset_occurrences: Vec<ProviderKey>,
}

impl DerivedWrite {
    /// An empty derived write (nothing to upsert or remove).
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    /// Returns `true` if there is nothing to write.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.fts.is_empty()
            && self.occurrences.is_empty()
            && self.messages.is_empty()
            && self.state_changes.is_empty()
            && self.thread_assignments.is_empty()
            && self.msgid_refs.is_empty()
            && self.addresses.is_empty()
            && self.memberships.is_empty()
            && self.event_index.is_empty()
            && self.participants.is_empty()
            && self.removed.is_empty()
    }

    /// Adds the rows of a mail projection ([`engine_core::search_index::project_message`]):
    /// its full-text document, message row, address junctions, and memberships.
    pub fn push_mail(&mut self, projection: MailProjection) {
        let MailProjection {
            fts,
            row,
            addresses,
            memberships,
            refs,
        } = projection;
        self.fts.push(fts);
        self.messages.push(row);
        self.addresses.extend(addresses);
        self.memberships.extend(memberships);
        self.msgid_refs.extend(refs);
    }

    /// Adds a keyword-only change ([`engine_core::search_index::project_state_change`]).
    pub fn push_state_change(&mut self, row: MailStateRow) {
        self.state_changes.push(row);
    }

    /// The dates for a message this write stores with no arrival from the server, read by a pass
    /// that began at `began`: the one a message stored for the first time gets, by key where that
    /// is not `began` ([`arrived_by`](Self::arrived_by)).
    #[must_use]
    pub fn first_dates(&self, began: UtcDateTime) -> BTreeMap<&ProviderKey, UtcDateTime> {
        self.arrived_by
            .iter()
            .map(|(key, latest)| (key, began.min(*latest)))
            .collect()
    }

    /// The messages whose state this write reports, each with the axes of it the server spoke
    /// for: every axis of a message written whole, and of a state change its keywords plus the
    /// mailboxes and categories it carries. A queued change to an axis the server did not speak
    /// for stays as it was shown ([`StateEdit`](engine_core::write::StateEdit)).
    #[must_use]
    pub fn state_written(&self) -> Vec<(&ProviderKey, Vec<MembershipKind>)> {
        let whole = self.messages.iter().map(|row| {
            let axes = vec![
                MembershipKind::Keyword,
                MembershipKind::Mailbox,
                MembershipKind::Category,
            ];
            (&row.key, axes)
        });
        let changed = self.state_changes.iter().map(|row| {
            let mut axes = vec![MembershipKind::Keyword];
            if row.mailboxes.is_some() {
                axes.push(MembershipKind::Mailbox);
            }
            if row.categories.is_some() {
                axes.push(MembershipKind::Category);
            }
            (&row.key, axes)
        });
        whole.chain(changed).collect()
    }

    /// Adds the rows of an event projection ([`engine_core::search_index::project_event`]):
    /// its full-text document, scalar row, participant junctions, and memberships.
    /// Occurrence rows are added separately (they come from recurrence expansion).
    pub fn push_event(&mut self, projection: EventProjection) {
        let EventProjection {
            fts,
            index,
            participants,
            memberships,
        } = projection;
        self.fts.push(fts);
        self.event_index.push(index);
        self.participants.extend(participants);
        self.memberships.extend(memberships);
    }
}

/// Counts from a successful apply, for diagnostics.
///
/// Idempotency is defined by *state* — a replayed batch leaves identical rows —
/// not by these counts, which simply report the work the apply performed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncApplied {
    /// Objects upserted.
    pub upserted: usize,
    /// Local rows tombstoned (snapshot reconciliation or explicit removals).
    pub tombstoned: usize,
    /// Pending-op reconciliations applied.
    pub reconciled: usize,
}

/// Counts from a local mail prune, for diagnostics and tests.
///
/// A prune drops an account's locally-stored mail whose date falls outside a
/// narrowed [`SyncWindow`](engine_core::sync::SyncWindow) without a live provider —
/// the offline counterpart of the reachable "clear cursors + re-snapshot under the
/// narrower window" path (`store-and-sync.md`). `messages_removed` counts the mail objects
/// tombstoned.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PruneReport {
    /// Mail objects removed (each with its derived search/thread/occurrence rows).
    pub messages_removed: usize,
}

/// Counts from a content-addressed blob sweep, for diagnostics and tests.
///
/// Blobs are named by the hash of their bytes so two copies of one message share a
/// file, which also means no single row owns one — they are reclaimed by a sweep of
/// the blob area against the rows that still name a hash, not by the delete that
/// dropped the last of those rows (`store-and-sync.md`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SweepReport {
    /// Blob files removed because no row named their hash.
    pub blobs_removed: usize,
    /// Bytes those files occupied.
    pub bytes_reclaimed: u64,
}

impl SweepReport {
    /// Folds another namespace's counts into this one.
    #[must_use]
    pub fn merge(self, other: Self) -> Self {
        Self {
            blobs_removed: self.blobs_removed + other.blobs_removed,
            bytes_reclaimed: self.bytes_reclaimed + other.bytes_reclaimed,
        }
    }
}

/// A planned match between an incoming synced object and an outstanding pending
/// op (e.g. by generated `Message-ID`), resolved inside the apply transaction.
///
/// The match is planned off-transaction by reading pending ops, so there is a
/// TOCTOU window. Inside the apply the store re-validates that the op is still in
/// `expected`; on mismatch it **skips** the reconciliation and stores the
/// incoming object normally, leaving duplicate suppression to presentation-layer
/// dedup (`store-and-sync.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingReconciliation {
    /// The pending op being resolved.
    pub op: PendingOpId,
    /// The state the planner observed the op in; the apply skips if it no longer
    /// holds.
    pub expected: PendingOpState,
    /// The provider key the op resolves to (the now-synced object).
    pub resolves_to: ProviderKey,
}

impl PendingReconciliation {
    /// Plans a reconciliation of `op` (expected to be in `expected`) to the
    /// provider key it produced.
    #[must_use]
    pub fn new(op: PendingOpId, expected: PendingOpState, resolves_to: ProviderKey) -> Self {
        Self {
            op,
            expected,
            resolves_to,
        }
    }
}

/// The all-or-nothing set committed by `apply_sync_update` for one scope.
///
/// Bundled as one struct so the atomic set is self-documenting. The derived rows
/// and reconciliations are precomputed by pure engine code before the call. Built with
/// [`new`](Self::new) or [`with_cursor`](Self::with_cursor), so a later field breaks no caller.
#[derive(Debug)]
#[non_exhaustive]
pub struct ApplyBatch<'a, T: SyncObject> {
    /// Provider-normalized objects for the scope, as a delta or a snapshot.
    pub update: &'a SyncUpdate<T>,
    /// Precomputed full-text, structured, and occurrence rows for the same objects.
    pub derived: &'a DerivedWrite,
    /// Pending-op reconciliations to resolve in the same transaction.
    pub reconcile: &'a [PendingReconciliation],
    /// Sent-recipient observations committed atomically with this object page.
    pub recipient_observations: &'a [RecipientObservation],
    /// The cursor to advance to on commit, or `None` to **leave the scope cursor
    /// unchanged**.
    ///
    /// `None` is for **incremental/streaming** applies: a fetch that spans many
    /// pages commits each page additively (objects + derived rows become visible)
    /// without yet marking the scope synced, then a final apply carries the real
    /// `Some(cursor)`. A crash mid-stream therefore leaves the prior cursor intact,
    /// so the next sync re-runs from it (idempotently) rather than skipping the
    /// un-applied pages.
    pub next_state: Option<&'a SyncState>,
    /// Whether this commit ends its pass: with it, the pass has reported everything the server had
    /// to say about the scope.
    ///
    /// A message no commit of the pass wrote has then not changed, which is the server's word on a
    /// change to it that was let go. A cursor does not say so: a streaming pass records one with
    /// each page. Set where a cursor is given at once, and for a streaming pass on its last commit
    /// ([`ending_pass`](Self::ending_pass)).
    pub ends_pass: bool,
    /// When the pass that read these objects began reading the server, or `None` for "as of
    /// now".
    ///
    /// A queued state change the server accepted after this instant may be missing from what
    /// the pass read, so the store keeps showing it over the page
    /// ([`StateEdit`](engine_core::write::StateEdit)). Without it, a pass that read a message
    /// just before the change landed would undo it on screen until the next pass.
    ///
    /// It is also the arrival of a message first stored by this pass that the server gave none
    /// for ([`MailRow::date_utc`]), unless [`arrived_by`](DerivedWrite::arrived_by) says it is
    /// older. Mail the server takes in while the pass runs is read by the next one, and must not
    /// be older than what this one dated. A date such a message already has and that lies after
    /// this instant comes back to it: what a pass read had arrived when it began.
    pub observed_from: Option<UtcDateTime>,
    /// The collection's [`CollectionTag`] as the listing read it **before** this pass fetched
    /// its members, recorded with `next_state` and only with it: a streaming page leaves the
    /// recorded tag as it is. `None` clears it, so the next pass asks the collection again.
    ///
    /// Read before the fetch, so a member changed while the pass ran moves the listing past
    /// what is recorded and the next pass fetches it; a tag read afterwards could claim a
    /// change the pass never saw.
    pub collection_tag: Option<&'a CollectionTag>,
    /// The date window a **windowed** event scope's cursor was opened over, recorded with
    /// `next_state` and only with it. `None` leaves the recorded window as it is: a delta
    /// continues the window its cursor was opened over, so only the pass that opened one names it.
    ///
    /// Read back by [`StoreRead::fetch_window`](crate::StoreRead::fetch_window): inside it the
    /// scope holds every event the server has, outside it only what happened to arrive.
    pub fetch_window: Option<Horizon>,
    /// Whether the pass met items it could not read, recorded with `next_state` and only with it.
    ///
    /// The cursor moves past such an item, so the store notes on the scope which build skipped it
    /// ([`unreadable_note`](Self::unreadable_note)). Opened by a build of another [`BuildId`], it
    /// clears the cursor and collection tag of every scope with a note, and the scope's next pass
    /// reads it afresh.
    pub unreadable: bool,
}

/// What a cursor apply does to its scope's note of the build that skipped items it could not read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnreadableNote {
    /// Leaves it as it is.
    Keep,
    /// Removes it: the scope was read afresh, and all of it could be read.
    Clear,
    /// Names this build, whatever stood there: the scope was read afresh, and this build is the
    /// one that could not read some of it.
    Replace(BuildId),
    /// Names this build where no build is named, and [`BuildId::several`] where another one is. A
    /// delta does not show what the other skipped, and either may read what the other could not,
    /// so the next open by any build has to bring the fresh read.
    Add(BuildId),
}

impl<'a, T: SyncObject> ApplyBatch<'a, T> {
    /// Assembles an apply batch that advances the cursor to `next_state` on commit.
    #[must_use]
    pub fn new(
        update: &'a SyncUpdate<T>,
        derived: &'a DerivedWrite,
        reconcile: &'a [PendingReconciliation],
        next_state: &'a SyncState,
    ) -> Self {
        Self::with_cursor(update, derived, reconcile, Some(next_state))
    }

    /// Assembles an apply batch with an explicit cursor disposition: `Some(state)`
    /// advances the cursor, `None` leaves it unchanged (a streaming page).
    #[must_use]
    pub fn with_cursor(
        update: &'a SyncUpdate<T>,
        derived: &'a DerivedWrite,
        reconcile: &'a [PendingReconciliation],
        next_state: Option<&'a SyncState>,
    ) -> Self {
        Self {
            update,
            derived,
            reconcile,
            recipient_observations: &[],
            next_state,
            ends_pass: next_state.is_some(),
            observed_from: None,
            collection_tag: None,
            fetch_window: None,
            unreadable: false,
        }
    }

    /// What a store opened by `build` does to the scope's note when it records this batch's
    /// cursor. A store opened by no named build writes none.
    #[must_use]
    pub fn unreadable_note(&self, build: Option<&BuildId>) -> UnreadableNote {
        match (self.update.is_snapshot(), self.unreadable, build) {
            (true, false, _) => UnreadableNote::Clear,
            (true, true, Some(build)) => UnreadableNote::Replace(build.clone()),
            (false, true, Some(build)) => UnreadableNote::Add(build.clone()),
            (false, false, _) | (_, true, None) => UnreadableNote::Keep,
        }
    }

    /// Says whether this commit ends its pass ([`ends_pass`](Self::ends_pass)).
    #[must_use]
    pub fn ending_pass(mut self, ends: bool) -> Self {
        self.ends_pass = ends;
        self
    }

    /// Records when the pass that read these objects began reading the server
    /// ([`observed_from`](Self::observed_from)).
    #[must_use]
    pub fn observed_from(mut self, started: UtcDateTime) -> Self {
        self.observed_from = Some(started);
        self
    }

    /// Records the collection's tag with the cursor ([`collection_tag`](Self::collection_tag)).
    #[must_use]
    pub fn with_collection_tag(mut self, tag: Option<&'a CollectionTag>) -> Self {
        self.collection_tag = tag;
        self
    }

    /// Records the window the scope's cursor was opened over
    /// ([`fetch_window`](Self::fetch_window)).
    #[must_use]
    pub fn with_fetch_window(mut self, window: Option<Horizon>) -> Self {
        self.fetch_window = window;
        self
    }

    /// Says whether the pass met items it could not read ([`unreadable`](Self::unreadable)).
    #[must_use]
    pub fn with_unreadable(mut self, unreadable: bool) -> Self {
        self.unreadable = unreadable;
        self
    }

    /// Attaches observations that must commit atomically with the object page.
    #[must_use]
    pub fn with_recipient_observations(mut self, observations: &'a [RecipientObservation]) -> Self {
        self.recipient_observations = observations;
        self
    }
}

#[cfg(test)]
#[path = "apply_tests.rs"]
mod tests;
