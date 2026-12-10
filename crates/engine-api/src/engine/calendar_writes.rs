//! The outbox-mediated **calendar** writes on `Engine` — create, patch, replace-document,
//! RSVP, delete — each of which reconciles the store to the server's copy before it
//! returns.
//!
//! # Read-your-writes
//!
//! A calendar write returns a receipt, not a document: a CalDAV `PUT` answers with an
//! `ETag` and no body, a JMAP `CalendarEvent/set` with an id and no object. The driver
//! underneath these methods therefore leaves the store holding the **pre-write** event —
//! the old projection, the old `raw_ical`, the old revision (issue #65). A host that then
//! re-read the store would see the event it just replaced, and — worse — would build its
//! *next* edit's guard from the **superseded** revision and be refused with a `412` on a
//! write that should have succeeded.
//!
//! So every write here runs [`engine_sync::reconcile_calendar_events`] — an event-scope
//! delta, one round trip on either transport — the moment the write lands. The store then
//! holds what the **server** holds (never the bytes we sent: see the `engine_sync::calendar`
//! module docs for why storing our own copy would mask a server that silently dropped a
//! property), a delete is tombstoned locally instead of lingering until the next sync, and
//! an edit that moved the event moves its occurrence rows.
//!
//! The reconcile is a *local* step after a write the server has already accepted, so it
//! can never fail the write: it is reported as [`Reconciled`], not as an error.

use engine_core::{
    calendar::Event,
    ids::{AccountId, CalendarId, EventId},
    write::PendingOpId,
};
use engine_provider::{
    EventDeletion, EventDraft, EventPatch, EventRsvp, EventWrite, PatchTarget, Provider,
};
use engine_sync::{
    CalendarWriteOutcome, EventSyncReport, create_calendar_event, delete_calendar_event,
    patch_calendar_event, put_calendar_document, rsvp_calendar_event,
};

use super::{LEASE_TTL, map_sync_error, worker};
use crate::{ApiError, Engine};

/// A calendar write that **landed on the server**, and what the store now holds.
#[derive(Debug)]
pub struct CalendarWrite {
    /// The write itself: the durable op, the event it resolved to, its `UID`, and the
    /// revision the receipt carried.
    pub write: CalendarWriteOutcome,
    /// Whether the store was brought up to the server's copy of it.
    pub reconciled: Reconciled,
}

/// A calendar delete that **landed on the server**, and what the store now holds.
#[derive(Debug)]
pub struct CalendarDelete {
    /// The durable op that recorded the delete (pollable via
    /// [`Engine::pending_op_state`]).
    pub op: PendingOpId,
    /// Whether the store was brought up to the server's copy — here, the event's absence.
    pub reconciled: Reconciled,
}

/// Whether the store holds the server's copy of a write that already succeeded.
///
/// **A write that did not reconcile is still a write.** Anything but
/// [`Applied`](Reconciled::Applied) means only the *local* copy is stale — the server has
/// the change. Never re-issue the write to "fix" it: that would write twice. Re-read it
/// instead, with [`Engine::reconcile_calendar_events`] or the next
/// [`Engine::sync_calendar`].
#[derive(Debug)]
#[non_exhaustive]
pub enum Reconciled {
    /// The post-write delta ran: the store holds the server's canonical event — or, for a
    /// delete, no event at all.
    Applied(EventSyncReport),
    /// Another pass held the account's event scope through every attempt the write made
    /// (about 0.8 s), so the delta could not run. The store still holds the pre-write copy.
    ///
    /// What the engine guarantees: the debt is recorded before each attempt, and the next pass
    /// of this engine over event scopes through the same provider ([`Engine::sync_calendar`],
    /// [`Engine::reconcile_calendar_events`], [`Engine::reach_calendar`], or another write's
    /// own re-read) reads it once it has released the scope, so the host need do nothing.
    /// The pass holding the scope may have read before the write, so waiting for it alone is
    /// not enough. What it does not: a read that then fails is dropped and left to the next
    /// sync, and a pass of another process on the same store, a restart, or a host that runs
    /// none of those passes again, leaves the store stale until it re-reads. A pass through
    /// another provider (another source for the account) never reads it.
    Busy,
    /// The delta itself failed — the provider fetch or the store apply. The store still
    /// holds the pre-write copy until something re-reads it.
    ///
    /// The error is carried whole, not flattened to a message, so a host can still classify
    /// it (an expired token is not a network blip) through the same
    /// [`FailureClass`](engine_core::error::FailureClass) chain every other engine error
    /// exposes. It is **not** a failed write.
    Failed(Box<ApiError>),
}

impl Engine {
    /// Creates a calendar event through the durable outbox, then reconciles the store to
    /// the server's copy of it.
    ///
    /// The host states the event it wants ([`EventDraft`] — a title, a start, a calendar)
    /// and the **adapter** serializes it: CalDAV builds an iCalendar document and `PUT`s it
    /// under `If-None-Match: *`; JMAP posts a JSCalendar object and the server assigns the
    /// id. So this call is the same on every transport, and the host never assembles a
    /// protocol payload.
    ///
    /// The create is recorded as a pending op (idempotent by `idempotency`, serialized on
    /// the event's `UID` so two writes to one event never race) **before** the provider side
    /// effect, so a crash never loses it (`north-star.md` Write Contract). `idempotency`
    /// must be **unique per write intent**. Returns the
    /// [`EventId`](engine_core::ids::EventId) the create resolved to — which on a
    /// server-assigning transport is revealed nowhere else — the new revision if the server
    /// reported one, the op id (pollable via [`Engine::pending_op_state`]), and whether the
    /// store now holds the event ([`Reconciled`]).
    ///
    /// The new event's occurrences are materialized over the window the **store** already
    /// holds, so a write never has to be told what the UI is showing, and can never narrow
    /// what the host has expanded ([`Engine::expand_horizon`] owns the window).
    ///
    /// # Panics
    ///
    /// Panics if called outside a Tokio runtime with its timer enabled: a reconcile that finds
    /// its scope held pauses between attempts.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Sync`] if the create fails: an event already existing at the
    /// target is recorded `Failed` with a `Conflict` class — re-sync, do not blind-retry —
    /// and the error then returns. A store failure also surfaces as [`ApiError::Sync`]. A
    /// failure to *reconcile* is **not** an error (the create landed): it is reported in
    /// [`CalendarWrite::reconciled`].
    pub async fn create_calendar_event<P: Provider>(
        &self,
        provider: &P,
        account: &AccountId,
        idempotency: &str,
        draft: &EventDraft,
    ) -> Result<CalendarWrite, ApiError> {
        let write = create_calendar_event(
            provider,
            &self.store,
            account,
            worker(),
            LEASE_TTL,
            idempotency,
            draft,
        )
        .await
        .map_err(map_sync_error)?;
        let calendars = [draft.calendar.clone()];
        Ok(self.reconciling(provider, account, &calendars, write).await)
    }

    /// Edits a stored calendar event through the durable outbox, then reconciles the store
    /// to the server's copy of it.
    ///
    /// `base` is the event **as read from the store**, and `target` says whether the edit
    /// lands on the whole series or on one occurrence — a question with no safe default, so
    /// the product UI must ask (`calendar-semantics.md`). The adapter applies the patch in
    /// its own protocol: CalDAV rewrites only the touched lines of the stored iCalendar and
    /// `PUT`s it back under `If-Match`, JMAP hands a JSON-pointer patch to a server whose
    /// update verb is already a patch. Either way the properties the engine does not model —
    /// the alarms, the embedded zone, another client's `X-` properties — survive, because
    /// the document is **never** rebuilt from the lossy projection.
    ///
    /// Because the write reconciles, a host may edit the same event twice by re-reading it
    /// from the store in between: the second edit's guard is the revision the *server*
    /// reported, not the superseded one it wrote over.
    ///
    /// The edit is guarded by the revision `base` was read at. **Whether the server enforces
    /// that guard is not universal**: check
    /// [`Capabilities::calendar_write_guard`](engine_provider::Capabilities::calendar_write_guard).
    /// Under [`WriteGuard::Absent`](engine_provider::WriteGuard) a stale edit silently wins,
    /// so a successful write does not mean no concurrent edit was lost.
    ///
    /// # Panics
    ///
    /// Panics if called outside a Tokio runtime with its timer enabled: a reconcile that finds
    /// its scope held pauses between attempts.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Sync`] if the patch fails. A stale guard is recorded `Failed`
    /// with a `Conflict` class — re-sync, re-apply the edit to the fresh copy, resubmit;
    /// **never** blind-retry. A patch that would silently convert the event's time form (a
    /// zoned event to a UTC instant, an all-day event to a timed one) is rejected outright.
    /// A store failure also surfaces as [`ApiError::Sync`]. A failure to *reconcile* is
    /// **not** an error (the patch landed): it is reported in [`CalendarWrite::reconciled`].
    pub async fn patch_calendar_event<P: Provider>(
        &self,
        provider: &P,
        account: &AccountId,
        idempotency: &str,
        base: &Event,
        target: PatchTarget,
        patch: EventPatch,
    ) -> Result<CalendarWrite, ApiError> {
        let write = patch_calendar_event(
            provider,
            &self.store,
            account,
            worker(),
            LEASE_TTL,
            idempotency,
            base,
            target,
            patch,
        )
        .await
        .map_err(map_sync_error)?;
        let calendars = calendars_of(base);
        Ok(self.reconciling(provider, account, &calendars, write).await)
    }

    /// Replaces a calendar event's whole stored document through the durable outbox, then
    /// reconciles the store to the server's copy of it.
    ///
    /// **Not the way to edit an event** — [`patch_calendar_event`](Self::patch_calendar_event)
    /// is. This is the escape hatch for operations that are naturally a finished document
    /// rather than a property patch, today the iMIP RSVP primitive
    /// (`provider_caldav::imip::set_my_partstat`), and only a document-oriented adapter
    /// supports it at all.
    ///
    /// # Panics
    ///
    /// Panics if called outside a Tokio runtime with its timer enabled: a reconcile that finds
    /// its scope held pauses between attempts.
    ///
    /// # Errors
    ///
    /// As [`patch_calendar_event`](Self::patch_calendar_event), plus an `InvalidState` from
    /// an adapter with no whole-document write verb (JMAP).
    pub async fn put_calendar_document<P: Provider>(
        &self,
        provider: &P,
        account: &AccountId,
        idempotency: &str,
        write: &EventWrite,
    ) -> Result<CalendarWrite, ApiError> {
        let outcome = put_calendar_document(
            provider,
            &self.store,
            account,
            worker(),
            LEASE_TTL,
            idempotency,
            write,
        )
        .await
        .map_err(map_sync_error)?;
        let calendars = self.stored_calendars_of(account, &write.event).await;
        Ok(self
            .reconciling(provider, account, &calendars, outcome)
            .await)
    }

    /// Answers an invitation through the durable outbox, then reconciles the store to the
    /// server's copy of the event.
    ///
    /// **The one verb that tells someone.** Every other calendar write changes the user's
    /// own copy; this one makes the server emit the iTIP `REPLY` the organizer is waiting
    /// for. That is why it is not a [`patch_calendar_event`](Self::patch_calendar_event) of
    /// the attendee array — the same bytes would change and nobody would be told — and why
    /// each adapter routes it through its own scheduling path: Graph's `accept`/`decline`
    /// action, Google's `sendUpdates`, a conditional `PUT` that an RFC 6638 server notices,
    /// a JMAP `participationStatus` its server schedules on.
    ///
    /// `base` is the event **as read from the store**, and `rsvp.attendee` is the address
    /// the invitation **matched** — on an aliased account, not the account's primary
    /// identity ([`EventRsvp`]).
    ///
    /// **Read [`Capabilities::calendar_rsvp`](engine_provider::Capabilities::calendar_rsvp)
    /// first.** It says whether the transport can answer at all, whether a note reaches the
    /// organizer, whether the user may decline to notify them, and how strong the guard is
    /// — which for an RSVP is **not** always
    /// [`calendar_write_guard`](engine_provider::Capabilities::calendar_write_guard), since
    /// Graph's action endpoint accepts no precondition. An adapter refuses a control it
    /// cannot honour rather than dropping it, so a host that skips the check gets an error
    /// instead of a silent lie.
    ///
    /// Because the write reconciles, the answer is visible in the store when this returns —
    /// including a decline that the provider responded to by removing the event.
    ///
    /// # Panics
    ///
    /// Panics if called outside a Tokio runtime with its timer enabled: a reconcile that finds
    /// its scope held pauses between attempts.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Sync`] if the RSVP fails. A stale guard is recorded `Failed` with
    /// a `Conflict` class — re-sync, re-read, answer again; **never** blind-retry, which on
    /// a transport that already applied it would answer twice. An event with no `ATTENDEE`
    /// at that address, or a request for a control the transport does not honour, is an
    /// `InvalidState`. A store failure also surfaces as [`ApiError::Sync`]. A failure to
    /// *reconcile* is **not** an error (the answer landed): it is reported in
    /// [`CalendarWrite::reconciled`].
    pub async fn rsvp_calendar_event<P: Provider>(
        &self,
        provider: &P,
        account: &AccountId,
        idempotency: &str,
        base: &Event,
        rsvp: &EventRsvp,
    ) -> Result<CalendarWrite, ApiError> {
        let write = rsvp_calendar_event(
            provider,
            &self.store,
            account,
            worker(),
            LEASE_TTL,
            idempotency,
            base,
            rsvp,
        )
        .await
        .map_err(map_sync_error)?;
        let calendars = calendars_of(base);
        Ok(self.reconciling(provider, account, &calendars, write).await)
    }

    /// Deletes a calendar event — or **one of its occurrences** — through the durable outbox,
    /// guarded by the revision the caller read it at, then reconciles the store. A whole-event
    /// delete **tombstones the local row**, so the event is gone from every read (and every
    /// occurrence row) as soon as this returns; removing one occurrence leaves the series and
    /// re-expands it without that instance.
    ///
    /// `base` is the event as the caller read it, and only a
    /// [`DeleteTarget::Occurrence`](engine_provider::DeleteTarget::Occurrence) needs it — see
    /// [`delete_calendar_event`](engine_sync::delete_calendar_event).
    ///
    /// Recorded as a pending op (idempotent by `idempotency`, serialized on the event's
    /// `UID`, which the deletion carries) **before** the provider side effect, so a crash
    /// never loses it (`north-star.md` Write Contract). `idempotency` must be **unique per
    /// delete intent**. An already-gone event resolves as success (the delete is
    /// idempotent).
    ///
    /// # Panics
    ///
    /// Panics if called outside a Tokio runtime with its timer enabled: a reconcile that finds
    /// its scope held pauses between attempts.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Sync`] if the delete fails: a stale guard is recorded `Failed`
    /// with a `Conflict` class — re-sync, then retry — and the error then returns. A store
    /// failure also surfaces as [`ApiError::Sync`]. A failure to *reconcile* is **not** an
    /// error (the delete landed): it is reported in [`CalendarDelete::reconciled`].
    pub async fn delete_calendar_event<P: Provider>(
        &self,
        provider: &P,
        account: &AccountId,
        idempotency: &str,
        base: Option<&Event>,
        deletion: &EventDeletion,
    ) -> Result<CalendarDelete, ApiError> {
        // Read before the delete: the reconcile tombstones the event, and its calendars are
        // only known while the store still holds it.
        let calendars = match base {
            Some(base) => calendars_of(base),
            None => self.stored_calendars_of(account, &deletion.event).await,
        };
        let op = delete_calendar_event(
            provider,
            &self.store,
            account,
            worker(),
            LEASE_TTL,
            idempotency,
            base,
            deletion,
        )
        .await
        .map_err(map_sync_error)?;
        Ok(CalendarDelete {
            op,
            reconciled: self
                .reconcile_after_write(provider, account, &calendars)
                .await,
        })
    }

    /// Pairs a landed write with the reconcile that follows it.
    async fn reconciling<P: Provider>(
        &self,
        provider: &P,
        account: &AccountId,
        calendars: &[CalendarId],
        write: CalendarWriteOutcome,
    ) -> CalendarWrite {
        CalendarWrite {
            reconciled: self
                .reconcile_after_write(provider, account, calendars)
                .await,
            write,
        }
    }

    /// The calendars the store holds `event` in, read for a write that names only the event.
    /// Empty when the store does not hold it, or cannot be read: the reconcile then covers
    /// every listed calendar rather than guess one.
    async fn stored_calendars_of(&self, account: &AccountId, event: &EventId) -> Vec<CalendarId> {
        self.events_by_keys(account, std::slice::from_ref(event.key()))
            .await
            .map(|events| events.iter().flat_map(calendars_of).collect())
            .unwrap_or_default()
    }

    /// Re-reads the events of `calendars` after a write the server has **already accepted**:
    /// one delta per event scope they answer, so a write to one calendar re-reads that one.
    /// With no calendar named, every listed calendar's scope is re-read.
    ///
    /// Returns [`Reconciled`] rather than a `Result` on purpose: the write is committed and
    /// durable, so a failure here means the local copy is stale — never that the write
    /// failed. Surfacing it as an error would invite a host to re-issue a write the server
    /// has already applied.
    async fn reconcile_after_write<P: Provider>(
        &self,
        provider: &P,
        account: &AccountId,
        calendars: &[CalendarId],
    ) -> Reconciled {
        let listed: Vec<CalendarId>;
        let calendars = if calendars.is_empty() {
            listed = match self.calendars(account).await {
                Ok(listed) => listed.into_iter().map(|calendar| calendar.id).collect(),
                Err(err) => return Reconciled::Failed(Box::new(err)),
            };
            &listed
        } else {
            calendars
        };
        let mut scopes = Vec::new();
        let mut report = EventSyncReport::default();
        // Every scope is tried, so each one a pass holds is owed its re-read.
        let mut busy = false;
        for calendar in calendars {
            let scope = provider.event_scope(account, calendar);
            if scopes.contains(&scope) {
                continue;
            }
            scopes.push(scope);
            match self
                .reconcile_written_calendar(provider, account, calendar)
                .await
            {
                Ok(one) => report.absorb(&one),
                Err(ApiError::Busy) => busy = true,
                Err(err) => return Reconciled::Failed(Box::new(err)),
            }
        }
        if busy {
            Reconciled::Busy
        } else {
            Reconciled::Applied(report)
        }
    }
}

/// The calendars an event belongs to.
fn calendars_of(event: &Event) -> Vec<CalendarId> {
    event.calendars.iter().cloned().collect()
}
