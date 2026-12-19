//! Reading events by id, whole, without a store.
//!
//! A host that keeps no store has no [`Event`] to hand a write as its base, and no series to
//! expand. It knows ids (from its own `CalendarEvent/query`, or from a view it drew), and reads
//! the events behind them here, normalized as [`CalendarSync::sync_events`] normalizes them.
//!
//! [`CalendarSync::sync_events`]: engine_provider::CalendarSync::sync_events

use std::collections::HashSet;

use engine_core::{
    calendar::Event,
    ids::{EventId, ProviderKey},
};
use engine_provider::ProviderResult;

use crate::{
    JmapProvider,
    calendar::event_from_json,
    fetch::{MemberFetch, get_ids},
    request::capability,
};

impl JmapProvider {
    /// The events of the calendar account that `ids` name, each read whole: every property, so a
    /// series carries its rules and overrides. An id the account no longer has is absent from
    /// the result, and an id named twice is read once. The result is in no order to rely on:
    /// match an event to its id by [`Event::id`].
    ///
    /// The ids are asked `maxObjectsInGet` at a time, one request each; no ids is no request.
    ///
    /// # Errors
    ///
    /// Returns a classified [`ProviderError`](engine_provider::ProviderError): the session has
    /// no calendar account, a request fails, or an event the server sends cannot be read.
    pub async fn fetch_events(&self, ids: &[EventId]) -> ProviderResult<Vec<Event>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let account = self.calendar_account()?;
        let fetch = MemberFetch {
            executor: self.executor.as_ref(),
            account: &account,
            using: &[capability::CORE, capability::CALENDARS],
            type_name: "CalendarEvent",
            properties: None,
        };
        let mut named = HashSet::new();
        let keys: Vec<ProviderKey> = ids
            .iter()
            .map(|id| id.key().clone())
            .filter(|key| named.insert(key.clone()))
            .collect();
        let page = self.executor.session().limits().max_objects_in_get.max(1);
        let mut events = Vec::with_capacity(ids.len());
        for chunk in keys.chunks(page) {
            events.extend(get_ids(&fetch, chunk, event_from_json).await?);
        }
        Ok(events)
    }
}
