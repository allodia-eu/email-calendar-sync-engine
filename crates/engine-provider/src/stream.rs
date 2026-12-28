//! The email streaming primitive: a pull [`Stream`] of [`EmailChunk`]s.
//!
//! This is the shape every mail adapter produces for a sync pass. It **decouples
//! two knobs a single page size used to conflate** (`store-and-sync.md`):
//!
//! - **fetch batching** — how many objects the adapter pulls per network round trip (an IMAP `UID
//!   FETCH` window, a JMAP `Email/get` page, a Graph delta page's `odata.maxpagesize`);
//! - **streaming granularity** — how many objects it emits per [`EmailChunk`], the unit the
//!   orchestrator commits and reports.
//!
//! A large batch with a small chunk gives *both* few round trips *and*
//! row-as-it-arrives commits: an IMAP adapter parses `FETCH` responses off the wire
//! and yields a chunk every `chunk_size` messages **within** one batched fetch, so a
//! host surfaces mail before the whole batch has downloaded.
//!
//! Each chunk also carries how the orchestrator must apply it — a
//! [`PassMode`] (additive-and-resumable versus reconciling) and an optional
//! [`advance_to`](EmailChunk::advance_to) checkpoint cursor — so a killed cold sync
//! resumes from where it stopped rather than restarting (`store-and-sync.md`).

use std::collections::BTreeSet;

use engine_core::{
    ids::{AccountId, ProviderKey},
    mail::{MailStateChange, Message},
    sync::{SyncState, SyncUpdate, Widening},
};
use futures_core::stream::Stream;

use crate::{
    DEFAULT_DRAIN_PAGE, ListedAfter, Provider, ProviderError, ProviderResult, ScopeSync,
    error::unsupported,
};

/// How the orchestrator must apply a pass's chunks — set by the adapter, constant
/// across every chunk of one pass, except that a reconcile that could not list its scope whole
/// ends on an [`Additive`](Self::Additive) chunk and so tombstones nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PassMode {
    /// Apply each chunk **additively** (upserts plus explicit `removed` keys) and
    /// advance the cursor to each chunk's [`advance_to`](EmailChunk::advance_to)
    /// checkpoint. Never tombstones.
    ///
    /// The first (cold) sync — nothing is stored yet, so there is nothing to
    /// tombstone — and every steady-state delta. Because the cursor advances
    /// mid-pass, a crash resumes from the last committed checkpoint instead of
    /// re-downloading from the start.
    Additive,
    /// Apply each chunk additively but **hold** the cursor, accumulating the
    /// `present` id set across chunks; the final chunk (the one carrying
    /// [`advance_to`](EmailChunk::advance_to)) tombstones every local row absent
    /// from that accumulated set and advances the cursor in one commit.
    ///
    /// A reconciling re-snapshot — a `UIDVALIDITY` reset, a JMAP
    /// `cannotCalculateChanges`, or a non-QRESYNC flag/expunge reconcile — where
    /// local rows exist and must be reconciled against the server's current set. It
    /// is not checkpoint-resumable (a crash re-runs the pass), which is acceptable
    /// because it is the rare path.
    Reconcile,
}

impl PassMode {
    /// Whether a pass in this mode tombstones absent rows at its end.
    #[must_use]
    pub fn tombstones(self) -> bool {
        matches!(self, Self::Reconcile)
    }
}

/// One incrementally-delivered slice of an email sync pass.
///
/// Small enough to commit and surface on its own (the streaming granularity). All
/// chunks of one pass share [`mode`](EmailChunk::mode) and [`total`](EmailChunk::total);
/// [`advance_to`](EmailChunk::advance_to) marks the cursor to persist.
///
/// (`Message` is `PartialEq` but not `Eq`, so neither is this.)
#[derive(Debug, Clone, PartialEq)]
pub struct EmailChunk {
    /// How the orchestrator applies this chunk (constant across a pass, but see [`PassMode`]).
    pub mode: PassMode,
    /// Messages created or updated in this chunk (upserts).
    pub changed: Vec<Message>,
    /// Messages whose provider reported a **keyword change and nothing else**.
    ///
    /// Kept out of [`changed`](EmailChunk::changed) because these are partial: the store
    /// writes the flags and the keyword memberships and leaves every other column — and the
    /// normalized payload — alone. So a mark-read costs a row update rather than a re-fetch
    /// and a whole-object rewrite, and cannot destroy a field the provider never sent.
    ///
    /// An adapter that cannot tell a keyword change from a content change leaves this empty;
    /// its messages ride in `changed` as whole objects.
    pub patched: Vec<MailStateChange>,
    /// Keys explicitly removed in this chunk — a delta's destroyed ids, or a
    /// QRESYNC `VANISHED` set. Applied inline in either mode; empty when removals
    /// come only from [`PassMode::Reconcile`] tombstoning.
    pub removed: Vec<ProviderKey>,
    /// For [`PassMode::Reconcile`], the ids **this chunk covers**, accumulated by
    /// the orchestrator to drive end-of-pass tombstoning. Empty in
    /// [`PassMode::Additive`].
    pub present: Vec<ProviderKey>,
    /// The total objects in the pass, if the adapter can compute it (the progress
    /// denominator). Stable across chunks; `None` when unknown (a typical delta).
    pub total: Option<usize>,
    /// The cursor to persist after applying this chunk, or `None` to hold it:
    ///
    /// - [`PassMode::Additive`]: `Some(checkpoint)` on **every** chunk so a crash resumes from
    ///   here; the last chunk's checkpoint is the pass's final cursor.
    /// - [`PassMode::Reconcile`]: `None` on every chunk except the **last**, which carries the
    ///   final cursor and triggers tombstoning.
    pub advance_to: Option<SyncState>,
    /// See [`is_cut_short`](EmailChunk::is_cut_short).
    cut_short: bool,
    /// See [`unproven`](EmailChunk::unproven).
    unproven: Option<ListedAfter>,
}

impl EmailChunk {
    /// An additive chunk (cold backfill or delta): upserts + explicit removals,
    /// checkpointing the cursor to `checkpoint`.
    #[must_use]
    pub fn additive(
        changed: Vec<Message>,
        removed: Vec<ProviderKey>,
        total: Option<usize>,
        checkpoint: SyncState,
    ) -> Self {
        Self {
            mode: PassMode::Additive,
            changed,
            patched: Vec::new(),
            removed,
            present: Vec::new(),
            total,
            advance_to: Some(checkpoint),
            cut_short: false,
            unproven: None,
        }
    }

    /// An additive chunk that **holds** the cursor (upserts + explicit removals, no
    /// checkpoint) — for an adapter whose backfill is not cheaply resumable
    /// mid-pass (JMAP/Graph, fast HTTP paging), so intermediate chunks are visible
    /// but a final marker chunk carries the cursor. A crash re-runs the pass.
    #[must_use]
    pub fn additive_held(
        changed: Vec<Message>,
        removed: Vec<ProviderKey>,
        total: Option<usize>,
    ) -> Self {
        Self {
            mode: PassMode::Additive,
            changed,
            patched: Vec::new(),
            removed,
            present: Vec::new(),
            total,
            advance_to: None,
            cut_short: false,
            unproven: None,
        }
    }

    /// An intermediate reconcile chunk: upserts, carrying the `present` ids it
    /// covers, holding the cursor (the final chunk tombstones and advances).
    #[must_use]
    pub fn reconcile_page(
        changed: Vec<Message>,
        present: Vec<ProviderKey>,
        total: Option<usize>,
    ) -> Self {
        Self {
            mode: PassMode::Reconcile,
            changed,
            patched: Vec::new(),
            removed: Vec::new(),
            present,
            total,
            advance_to: None,
            cut_short: false,
            unproven: None,
        }
    }

    /// The final reconcile chunk: upserts, its `present` ids, and the cursor to
    /// advance to — the orchestrator tombstones absent rows against the accumulated
    /// present set on this commit.
    #[must_use]
    pub fn reconcile_last(
        changed: Vec<Message>,
        present: Vec<ProviderKey>,
        total: Option<usize>,
        cursor: SyncState,
    ) -> Self {
        Self {
            mode: PassMode::Reconcile,
            changed,
            patched: Vec::new(),
            present,
            removed: Vec::new(),
            total,
            advance_to: Some(cursor),
            cut_short: false,
            unproven: None,
        }
    }

    /// Attaches the keyword-only changes this chunk carries.
    #[must_use]
    pub fn with_patched(mut self, patched: Vec<MailStateChange>) -> Self {
        self.patched = patched;
        self
    }

    /// Marks this as the last chunk of a pass that ended before the server's changes did.
    #[must_use]
    pub fn with_cut_short(mut self) -> Self {
        self.cut_short = true;
        self
    }

    /// Whether the pass this chunk ends stopped before the server's changes ran out.
    ///
    /// The cursor advances to where the pass got and the next pass continues from it; until one
    /// comes back without the mark, the passes are not the whole difference since the first
    /// one's cursor. A snapshot that meets a passing failure fails and keeps its cursor. One that
    /// cannot list its scope whole for a reason that lasts ends cut short and
    /// [`unproven`](Self::unproven): its cursor counts as covering the scope, and no later pass
    /// fetches what it missed until the scope is listed again. A delta that a server's cap may
    /// have cut ends the same way: what it left out, new mail included, is in no later pass.
    #[must_use]
    pub fn is_cut_short(&self) -> bool {
        self.cut_short
    }

    /// Marks this as the last chunk of a listing that cannot prove itself whole, and says what the
    /// listing followed. A delta its server may have capped is marked as after
    /// [`ListedAfter::LostCheckpoint`]: its cursor is past what was left out.
    #[must_use]
    pub fn with_unproven(mut self, after: ListedAfter) -> Self {
        self.unproven = Some(after);
        self
    }

    /// Set where the server may have accepted changes before this listing began that none of its
    /// chunks carry: it listed keys without reading what changed, its server documents an answer
    /// that can be behind or capped, or it resumed a listing and saw only the rest of the keys.
    ///
    /// `Provider`'s sync does not read it. A host that decides from a pass deletes nothing by this
    /// one ([`Stopped::Listed`](crate::Stopped::Listed)).
    #[must_use]
    pub fn unproven(&self) -> Option<ListedAfter> {
        self.unproven
    }

    /// Whether this is the final chunk of a [`PassMode::Reconcile`] pass (the one
    /// that tombstones). Always `false` in [`PassMode::Additive`], where the stream
    /// simply ends after the last checkpointed chunk.
    #[must_use]
    pub fn is_reconcile_final(&self) -> bool {
        self.mode == PassMode::Reconcile && self.advance_to.is_some()
    }
}

/// Splits one **fully-fetched** page into intermediate content chunks of at most
/// `chunk_size` messages each (`0` = a single chunk) — for an adapter that fetches a
/// page whole over HTTP and re-chunks it for incremental commit (JMAP/Graph, where
/// the round trip is atomic so there is no wire-level streaming to exploit).
///
/// Every returned chunk **holds** the cursor (`advance_to == None`); the caller emits
/// a final marker chunk carrying the cursor after the last page. Metadata rides on
/// the **first** sub-chunk so the orchestrator accumulates it exactly once: the
/// page's `removed` keys, its `patched` state changes and (for `Reconcile`) its
/// `present` ids ride there. `total` (constant across the pass) rides on every chunk
/// so a determinate progress bar shows from the first commit.
#[must_use]
pub fn split_page(
    mode: PassMode,
    changed: Vec<Message>,
    patched: Vec<MailStateChange>,
    removed: Vec<ProviderKey>,
    present: Vec<ProviderKey>,
    total: Option<usize>,
    chunk_size: usize,
) -> Vec<EmailChunk> {
    let make =
        |batch: Vec<Message>, removed: Vec<ProviderKey>, present: Vec<ProviderKey>| match mode {
            PassMode::Additive => EmailChunk::additive_held(batch, removed, total),
            PassMode::Reconcile => EmailChunk {
                mode: PassMode::Reconcile,
                changed: batch,
                patched: Vec::new(),
                removed,
                present,
                total,
                advance_to: None,
                cut_short: false,
                unproven: None,
            },
        };
    if changed.is_empty() {
        // A page with no whole objects still needs one chunk to carry what it does
        // have — the state changes of a flag-only delta, or the destroyed keys of an
        // empty-arrivals one. Returning none here would drop them silently.
        return if patched.is_empty() && removed.is_empty() && present.is_empty() {
            Vec::new()
        } else {
            vec![make(Vec::new(), removed, present).with_patched(patched)]
        };
    }
    let mut patched = Some(patched);
    let step = if chunk_size == 0 {
        changed.len()
    } else {
        chunk_size
    };
    let mut chunks = Vec::new();
    let mut removed = Some(removed);
    let mut present = Some(present);
    let mut iter = changed.into_iter().peekable();
    while iter.peek().is_some() {
        let batch: Vec<Message> = iter.by_ref().take(step.max(1)).collect();
        // The metadata rides on the first sub-chunk only.
        chunks.push(
            make(
                batch,
                removed.take().unwrap_or_default(),
                present.take().unwrap_or_default(),
            )
            .with_patched(patched.take().unwrap_or_default()),
        );
    }
    chunks
}

/// A boxed pull stream of one email pass's chunks — what
/// [`Provider::stream_email`](crate::Provider::stream_email) and
/// [`Provider::widen_email`](crate::Provider::widen_email) return.
///
/// # The window
///
/// `stream_email`'s window is the account's sync window with any mailbox held further back
/// ([`MailboxWindows`](engine_core::sync::MailboxWindows)). A snapshot or backfill fetches what
/// the window of any mailbox a message is filed in admits, and no more: a folder-bound adapter
/// (IMAP, Graph) fetches under its own folder's `window_for`, and one whose scope is the whole
/// account (JMAP, Gmail) fetches the account's window and, beside it, each `deepened` mailbox's
/// own, never the account's older mail as a whole. A delta takes no date filter on any protocol;
/// the caller judges its arrivals with `MailboxWindows::admits`. A mailbox the server does not
/// have is not fetched further back.
///
/// # The two knobs (`store-and-sync.md`)
///
/// - `fetch_batch` bounds each **network round trip** (an IMAP `UID FETCH` window, a JMAP
///   `Email/get` page, a Graph delta page's `odata.maxpagesize`); `0` means the adapter's protocol
///   maximum.
/// - `chunk_size` bounds how many messages accumulate before a chunk is **yielded** — the streaming
///   granularity a host commits and renders; `0` means one chunk per batch.
///
/// A large `fetch_batch` with a small `chunk_size` gives *both* few round trips *and*
/// row-as-it-arrives commits. Each chunk carries a [`PassMode`] and an optional
/// [`advance_to`](EmailChunk::advance_to) checkpoint telling the caller how to apply it and how
/// far to advance the cursor, so a killed cold sync resumes.
///
/// # Widening
///
/// An adapter that can list a date range without giving up its delta cursor answers
/// `widen_email` with only the widening's `bands` (or, bound to one folder, its `band_for`), as
/// [`PassMode::Additive`] chunks that carry no `present` set and tombstone nothing, each
/// checkpointing the cursor it was handed with its position in the band. The last chunk advances
/// to that cursor with no band position left in it, so a band leaves the delta where it found it
/// and every change to a band message after it was read is replayed by the next delta. A position
/// rides through the deltas a caller runs before the band. Such an adapter says so with
/// [`Capabilities::with_band_widening`](crate::Capabilities::with_band_widening).
///
/// Any other adapter keeps the default, which **reopens**: a fresh pass over [`Widening::to`],
/// `stream_email` with no cursor, or from the cursor when the widening
/// [`resumes`](Widening::resumes), that cursor then being the fresh pass's own.
///
/// **Whether to continue a recorded position is the caller's to say** (`Widening::resumes`),
/// never the adapter's: only the caller knows whether a pass under a narrower window ran on the
/// scope since, which may have dropped mail the band had not reached. When it does not resume,
/// the adapter ignores any position and starts the band afresh. A caller applies band chunks and
/// a reopen's alike ([`EmailChunk::into_update`] under `Widening::to`) and never asks which it got.
///
/// Pull-based, so the adapter's fetch advances only when the orchestrator polls for
/// the next chunk (after committing the previous one): natural backpressure, no
/// unbounded buffering. Each item is a `Result`, so a mid-pass fetch error surfaces
/// as one `Err` and ends the stream. The `'a` lifetime ties the stream to the
/// borrowed adapter and arguments (an IMAP adapter holds its connection guard for
/// the stream's life).
pub type EmailStream<'a> =
    core::pin::Pin<Box<dyn Stream<Item = crate::ProviderResult<EmailChunk>> + Send + 'a>>;

/// Drains an [`EmailStream`] into one combined [`ScopeSync`] — the whole-scope convenience
/// behind [`Provider::sync_email`](crate::Provider::sync_email)'s default.
///
/// It lives here rather than inline in the trait because it is an *implementation* of the
/// streaming contract this module defines, not part of the seam adapters implement.
///
/// # Errors
///
/// The first chunk error, or [`ProviderError::invalid_state`] if the stream ended without a
/// final cursor to advance to.
pub(crate) async fn drain_email(mut stream: EmailStream<'_>) -> ProviderResult<ScopeSync<Message>> {
    use futures_util::StreamExt;

    let mut changed = Vec::new();
    let mut patched = Vec::new();
    let mut removed = Vec::new();
    let mut present = BTreeSet::new();
    let mut mode = PassMode::Additive;
    let mut next_cursor: Option<SyncState> = None;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        mode = chunk.mode;
        changed.extend(chunk.changed);
        patched.extend(chunk.patched);
        removed.extend(chunk.removed);
        present.extend(chunk.present);
        if let Some(cursor) = chunk.advance_to {
            next_cursor = Some(cursor);
        }
    }
    let next_cursor = next_cursor
        .ok_or_else(|| ProviderError::invalid_state("email stream ended without a final cursor"))?;
    // A reconcile pass tombstones against the accumulated present set; an additive pass (cold
    // backfill or delta) carries only explicit removals. For a first sync both are equivalent
    // (nothing local to tombstone).
    let update = match mode {
        // A reconcile pass is the scope's whole current state, so it carries no partials —
        // anything a chunk reported as one is superseded by the objects beside it.
        PassMode::Reconcile => SyncUpdate::snapshot(changed, present),
        PassMode::Additive => SyncUpdate::delta(changed, removed).with_patched(patched),
    };
    Ok(ScopeSync::new(update, next_cursor))
}

/// What [`Provider::stream_email`](crate::Provider::stream_email) answers on an adapter that
/// syncs no mail: one classified `Err`, so a capability-checking caller never relies on it.
pub(crate) fn unsupported_stream<'a>() -> EmailStream<'a> {
    Box::pin(futures_util::stream::once(async {
        Err(unsupported("mail sync"))
    }))
}

/// [`Provider::widen_email`](crate::Provider::widen_email)'s default, which **reopens**: a fresh
/// pass of `provider`'s own `stream_email` over [`Widening::to`], with no cursor, or from `cursor`
/// when the widening [`resumes`](Widening::resumes).
pub(crate) fn reopen<'a, P: Provider + ?Sized>(
    provider: &'a P,
    account: &'a AccountId,
    cursor: &'a SyncState,
    widening: &'a Widening,
    fetch_batch: usize,
    chunk_size: usize,
) -> EmailStream<'a> {
    let from = widening.resumes().then_some(cursor);
    provider.stream_email(
        account,
        from,
        widening.to().clone(),
        fetch_batch,
        chunk_size,
    )
}

/// [`Provider::sync_email`](crate::Provider::sync_email)'s default: `provider`'s own
/// `stream_email` under its [default window](crate::Provider::default_sync_window), drained
/// ([`drain_email`]) into one combined [`ScopeSync`].
pub(crate) async fn drain_whole<P: Provider + ?Sized>(
    provider: &P,
    account: &AccountId,
    cursor: Option<&SyncState>,
) -> ProviderResult<ScopeSync<Message>> {
    drain_email(provider.stream_email(
        account,
        cursor,
        provider.default_sync_window().into(),
        DEFAULT_DRAIN_PAGE,
        0,
    ))
    .await
}

#[cfg(test)]
#[path = "stream_tests.rs"]
mod tests;
