//! The calendar [`Provider`] implementation: one Google client serving every calendar of
//! the account.
//!
//! The calendar list syncs under the per-account [`SyncScope::GoogleCalendarList`], and each
//! calendar's events under a [`SyncScope::GoogleCalendar`] of its own
//! ([`event_scope`](CalendarSync::event_scope)), through that calendar's `events.list`. Google
//! addresses an event inside its calendar, so a write reaches the calendar the draft or the
//! stored event names. Unlike Graph, the time window is **optional**, and Google is
//! IANA-native (no display-zone request header).

use std::collections::BTreeSet;

use async_trait::async_trait;
use engine_core::{
    calendar::Event,
    error::FailureClass,
    ids::{AccountId, CalendarId},
    sync::{SyncScope, SyncState, SyncUpdate},
    time::Horizon,
};
use engine_provider::{
    CalendarListing, CalendarSync, CalendarUserAddresses, CalendarWrites, Capabilities,
    ConnectionInfo, EventDeletion, EventDraft, EventEdit, EventRsvp, EventWriteReceipt,
    OverrideSurvival, PageToken, Provider, ProviderResult, RsvpControls, ScopeSync, SyncKind,
    WriteGuard,
};

/// What a Google RSVP can and cannot control.
///
/// Both surrounding controls are native — a per-attendee `comment`, and `sendUpdates` to
/// decide whether the organizer is emailed — and the answer rides the same guarded
/// `events.patch` as any other edit, so it keeps the enforced `If-Match`. Declared once,
/// and used both to advertise and to enforce, so the two can never disagree.
const GOOGLE_RSVP: RsvpControls = RsvpControls {
    comment: true,
    suppress_notification: true,
    guard: WriteGuard::Enforced,
};

/// What a Google series edit costs the user.
///
/// The only transport that **overwrites an override's own fields**: renaming the series
/// renames the occurrence the user had renamed. Moving the series' time also destroys every
/// override; changing the rule does not. Measured, and re-measured by
/// `tests/live_calendar_survival.rs` against the real account.
const GOOGLE_OVERRIDE_SURVIVAL: OverrideSurvival = OverrideSurvival {
    survives_time_change: false,
    survives_rule_change: true,
    clobbers_own_fields: true,
};

use crate::{
    cal_fetch::{self, CalendarWindow, EventsPage},
    cal_id, cal_override, cal_write,
    transport::GoogleClient,
};

/// The calendar list is re-discovered as a snapshot each pass (`calendarList.list`), so it
/// carries no provider cursor of its own — like Gmail's label list.
const CALENDAR_LIST_CURSOR: &str = "google-calendars";

/// A Google Calendar read/sync/write provider for every calendar of one account.
///
/// Construct one with [`GoogleCalendarProvider::new`] from a connected [`GoogleClient`]. A
/// snapshot covers the window the engine names in [`CalendarSync::sync_events`] (Google's
/// `timeMin`/`timeMax`, optional to Google and always set here).
pub struct GoogleCalendarProvider {
    client: GoogleClient,
    capabilities: Capabilities,
}

impl core::fmt::Debug for GoogleCalendarProvider {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("GoogleCalendarProvider")
            .finish_non_exhaustive()
    }
}

impl GoogleCalendarProvider {
    /// Serves a connected client's calendars for event read/sync and writes.
    ///
    /// Google *enforces* the lost-update guard — a stale `If-Match` ETag is a `412` on a
    /// write — so, like Graph and unlike JMAP, it advertises [`WriteGuard::Enforced`].
    ///
    /// It also advertises [`Capabilities::calendar_scheduling`]: Google Calendar mails the
    /// invitations, replies and cancellations a write implies. `sendUpdates` chooses whom
    /// it tells, not whether the server is the one telling them, so — as on Graph — the
    /// caller never assembles an iMIP message itself. Nothing to discover: it is a property
    /// of the service.
    #[must_use]
    pub fn new(client: GoogleClient) -> Self {
        Self {
            client,
            capabilities: Capabilities::none()
                .with_changes_recorded()
                .with_calendars()
                .with_calendar_writes(WriteGuard::Enforced, GOOGLE_OVERRIDE_SURVIVAL)
                .with_calendar_rsvp(GOOGLE_RSVP)
                .with_calendar_scheduling()
                .with_conference_writes()
                // `timeMin`/`timeMax` bound the snapshot the `syncToken` continues.
                .with_windowed_events(),
        }
    }
}

#[async_trait]
impl Provider for GoogleCalendarProvider {
    fn connection_info(&self) -> ConnectionInfo {
        ConnectionInfo {
            http_version: self.client.http_version(),
            tls_version: self.client.tls_version(),
            ..ConnectionInfo::new(self.capabilities)
        }
    }

    /// Free/busy (`crate::free_busy`), on every account that has calendars.
    fn free_busy(&self) -> Option<&dyn engine_provider::FreeBusy> {
        Some(self)
    }

    /// The rooms in the calendar list (`crate::rooms`).
    fn rooms(&self) -> Option<&dyn engine_provider::Rooms> {
        Some(self)
    }
}

#[async_trait]
impl CalendarSync for GoogleCalendarProvider {
    fn calendar_scope(&self, account: &AccountId) -> SyncScope {
        SyncScope::GoogleCalendarList {
            account: account.clone(),
        }
    }

    fn event_scope(&self, account: &AccountId, calendar: &CalendarId) -> SyncScope {
        SyncScope::GoogleCalendar {
            account: account.clone(),
            calendar: calendar.clone(),
        }
    }

    async fn sync_calendars(
        &self,
        _account: &AccountId,
        _cursor: Option<&SyncState>,
    ) -> ProviderResult<CalendarListing> {
        // `calendarList.list` is a full snapshot every pass, so every calendar is present.
        let calendars = cal_fetch::calendars(&self.client).await?;
        let present = calendars.iter().map(|c| c.id.key().clone()).collect();
        Ok(ScopeSync::new(
            SyncUpdate::snapshot(calendars, present),
            SyncState::new(CALENDAR_LIST_CURSOR),
        )
        .into())
    }

    async fn sync_events(
        &self,
        _account: &AccountId,
        calendar: &CalendarId,
        cursor: Option<&SyncState>,
        window: Horizon,
    ) -> ProviderResult<ScopeSync<Event>> {
        self.events(calendar, cursor, window.into()).await
    }
}
impl engine_provider::MailboxWrites for GoogleCalendarProvider {}

impl GoogleCalendarProvider {
    pub(crate) fn client(&self) -> &GoogleClient {
        &self.client
    }

    /// One events pass over `calendar`: a delta from `cursor`, or a snapshot opened over
    /// `window` where there is no cursor or Google expired it.
    async fn events(
        &self,
        calendar: &CalendarId,
        cursor: Option<&SyncState>,
        window: CalendarWindow,
    ) -> ProviderResult<ScopeSync<Event>> {
        cal_id::listed(calendar)?;
        // Drain every `events.list` page into one update. A snapshot reconciles (its
        // `present` set tombstones absent rows); a delta carries explicit removals.
        let mut cursor = cursor;
        let mut page_token: Option<PageToken> = None;
        let mut changed = Vec::new();
        let mut removed = Vec::new();
        let mut present = BTreeSet::new();
        let mut overrides = Vec::new();
        let mut unreadable = Vec::new();
        let mut kind: Option<SyncKind> = None;
        let next_cursor = loop {
            let page = match cal_fetch::events_page(
                &self.client,
                calendar,
                cursor,
                page_token.as_ref(),
                Some(window),
            )
            .await
            {
                Ok(page) => page,
                // Google expired the stored syncToken (`410`): drop it and restart as a
                // full snapshot. Only before the first page is committed (`page_token`
                // still `None`) — after that the mode is fixed, exactly like Gmail.
                Err(err)
                    if cursor.is_some()
                        && page_token.is_none()
                        && err.failure_class() == FailureClass::NeedsResync =>
                {
                    cursor = None;
                    continue;
                }
                Err(err) => return Err(err.into()),
            };
            let EventsPage {
                page,
                overrides: page_overrides,
                unreadable: page_unreadable,
            } = page;
            kind.get_or_insert(page.kind);
            changed.extend(page.changed);
            removed.extend(page.removed);
            present.extend(page.present);
            overrides.extend(page_overrides);
            unreadable.extend(page_unreadable);
            if page.next_page.is_none() {
                break page.next_cursor;
            }
            page_token = page.next_page;
        };
        // Only now: an override names its master by id, and the master may have been on any
        // page of this pass — or, on a delta, on none of them.
        cal_override::fold_into(&mut changed, overrides);
        let update = match kind.unwrap_or(SyncKind::Delta) {
            SyncKind::Snapshot => SyncUpdate::snapshot(changed, present),
            SyncKind::Delta => SyncUpdate::delta(changed, removed),
        };
        Ok(ScopeSync::new(update, next_cursor).with_unreadable(unreadable))
    }
}

#[async_trait]
impl CalendarWrites for GoogleCalendarProvider {
    async fn create_event(
        &self,
        _account: &AccountId,
        draft: &EventDraft,
    ) -> ProviderResult<EventWriteReceipt> {
        cal_write::create_event(&self.client, cal_id::listed(&draft.calendar)?, draft).await
    }

    async fn patch_event(
        &self,
        _account: &AccountId,
        base: &Event,
        edit: &EventEdit,
    ) -> ProviderResult<EventWriteReceipt> {
        cal_write::patch_event(&self.client, base, edit).await
    }

    async fn rsvp_event(
        &self,
        _account: &AccountId,
        base: &Event,
        rsvp: &EventRsvp,
    ) -> ProviderResult<EventWriteReceipt> {
        GOOGLE_RSVP.accept(rsvp)?;
        cal_write::rsvp_event(&self.client, base, rsvp).await
    }

    async fn delete_event(
        &self,
        _account: &AccountId,
        _base: Option<&Event>,
        deletion: &EventDeletion,
    ) -> ProviderResult<()> {
        cal_write::delete_event(&self.client, deletion).await
    }

    /// The account's primary calendar id, which is the address Google organises and answers
    /// as for every calendar the account holds (`cal_fetch`). The account's aliases are not
    /// listed and nothing says Google does not answer for them, so the set is
    /// [`CalendarUserAddresses::Including`].
    async fn calendar_user_addresses(
        &self,
        _account: &AccountId,
    ) -> ProviderResult<CalendarUserAddresses> {
        let address = crate::cal_fetch::primary_calendar_address(&self.client).await?;
        Ok(CalendarUserAddresses::Including(vec![address]))
    }
}

#[cfg(test)]
#[path = "calendar_provider_tests.rs"]
mod tests;
