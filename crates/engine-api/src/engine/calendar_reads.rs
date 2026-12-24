//! An account's calendars, its events, and the occurrences a grid is laid out from, as the store
//! holds them.

use std::collections::HashSet;

use engine_core::{
    calendar::{Calendar, Event},
    ids::{AccountId, ProviderKey},
    sync::ObjectKind,
    time::Horizon,
};
use engine_store::{OccurrenceRow, StoreRead};

use super::decode_error;
use crate::{ApiError, Engine};

impl Engine {
    /// Lists one account's calendars (collections) — the synced calendar containers
    /// across the account's calendar scopes — for the host's calendar sidebar.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Store`] on a backend failure.
    pub async fn calendars(&self, account: &AccountId) -> Result<Vec<Calendar>, ApiError> {
        let mut calendars = Vec::new();
        for payload in self.objects_of(account, ObjectKind::Calendar).await? {
            calendars.push(serde_json::from_value(payload).map_err(|err| decode_error(&err))?);
        }
        Ok(calendars)
    }

    /// One account's materialized occurrences overlapping `window`, ascending by
    /// `(start, end, event)` across every calendar the account syncs.
    ///
    /// **This is the read a calendar grid pages over, and [`Engine::events`] is not.**
    /// Recurrence materializes into occurrence rows, not the master event
    /// (`store-and-sync.md`), so a host that lays out `events()` renders a weekly
    /// meeting exactly once — at the series start. Each row points back at its master
    /// via [`OccurrenceRow::event`]; join it against `events()` for the title, calendar
    /// membership, and participants.
    ///
    /// Only what a [`sync_calendar`](Engine::sync_calendar) already expanded is here.
    /// Reading past the horizon it materialized returns *nothing*, and re-syncing does
    /// not backfill it (a delta with no changes derives no occurrences) — advance it
    /// with [`Engine::expand_horizon`] first, or the grid will confidently render an
    /// empty week.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Store`] on a backend failure.
    pub async fn occurrences_in(
        &self,
        account: &AccountId,
        window: Horizon,
    ) -> Result<Vec<OccurrenceRow>, ApiError> {
        let mut occurrences = Vec::new();
        for scope in self.scopes_of(account, ObjectKind::Event).await? {
            occurrences.extend(self.store.scope_occurrences(&scope, window).await?);
        }
        // Each scope is sorted; the merge across an account's calendars is not.
        occurrences.sort_by(|a, b| {
            (a.start, a.end, &a.event, a.recurrence_id).cmp(&(
                b.start,
                b.end,
                &b.event,
                b.recurrence_id,
            ))
        });
        Ok(occurrences)
    }

    /// Lists one account's events — the synced calendar event objects (the projected
    /// envelope; recurrence materializes into occurrences in the store) across the
    /// account's calendar scopes. For the agenda/event list; pair with
    /// [`Engine::search_calendar`] for filtered or ranked views, or with
    /// [`Engine::occurrences_in`] to lay a recurring series out on a grid.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Store`] on a backend failure.
    pub async fn events(&self, account: &AccountId) -> Result<Vec<Event>, ApiError> {
        let mut events = Vec::new();
        for payload in self.objects_of(account, ObjectKind::Event).await? {
            events.push(serde_json::from_value(payload).map_err(|err| decode_error(&err))?);
        }
        Ok(events)
    }

    /// The events named by provider `keys` within an account — a targeted resolve for the
    /// event-detail read and the grid's occurrence→master join, **without deserializing the
    /// whole calendar**. The calendar counterpart of [`Engine::messages_by_keys`], and the
    /// read to reach for whenever a caller wants a *known* handful of events rather than the
    /// account's entire event history: on a real diary [`Engine::events`] decodes every one
    /// of thousands of event payloads, where this decodes only the `keys` asked for.
    ///
    /// A provider key is unique within an account and lives in one calendar scope, so each
    /// resolved key is dropped from the wanted set and never probed in a later scope. Keys
    /// not found (moved, tombstoned) are simply absent; order is unspecified. Empty `keys`
    /// returns nothing without touching the store.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Store`] on a backend failure.
    pub async fn events_by_keys(
        &self,
        account: &AccountId,
        keys: &[ProviderKey],
    ) -> Result<Vec<Event>, ApiError> {
        let mut wanted: HashSet<ProviderKey> = keys.iter().cloned().collect();
        let mut events = Vec::new();
        for scope in self.scopes_of(account, ObjectKind::Event).await? {
            if wanted.is_empty() {
                break;
            }
            for key in wanted.iter().cloned().collect::<Vec<_>>() {
                if let Some(payload) = self.store.object_payload(&scope, &key).await? {
                    events.push(serde_json::from_value(payload).map_err(|err| decode_error(&err))?);
                    wanted.remove(&key);
                }
            }
        }
        Ok(events)
    }
}
