//! Calendar-list and event snapshot/delta fetch + paging for the Google calendar
//! provider.
//!
//! Events sync through `events.list` with a per-calendar `nextSyncToken` — Google's
//! incremental cursor. Unlike Graph's *mandatory* `calendarView` window, the time window
//! (`timeMin`/`timeMax`) is **optional** and applies only to the initial (snapshot)
//! request (a `syncToken` request cannot also carry a window). `singleEvents=false`
//! returns the series **master** (with its `RRULE`) and standalone **single** events; the
//! engine expands the master locally. An entry carrying `recurringEventId` is an occurrence
//! somebody changed — not an object of its own, but an exception *of* its series, so it is
//! set aside here and folded onto that series once the pass is in
//! ([`cal_override`](crate::cal_override)). A `status:"cancelled"` entry is a tombstone
//! **unless** it is one of those, in which case it is that occurrence's exclusion. A `410`
//! on a stale `syncToken` classifies as `NeedsResync`, restarting the pass as a snapshot
//! (the same mechanism as Gmail's history-expiry).

use engine_core::{
    calendar::{Calendar, Event},
    ids::CalendarId,
    sync::SyncState,
    time::{CalendarDate, Horizon},
};
use engine_provider::{PageToken, SyncKind, SyncPage, UnreadableItem, readable};
use serde_json::Value;

use crate::{
    cal_id,
    cal_normalize::{calendar_from_json, event_from_json},
    cal_override::{PendingOverride, pending_override, series_key},
    error::GoogleError,
    json::{opt_str, req_str},
    transport::{GoogleClient, encode_query_value},
};

/// The Google Calendar v3 API root.
const CALENDAR_BASE: &str = "/calendar/v3";

/// Cursor placeholder for an intermediate page (the drain ignores it until the final page
/// carries the `nextSyncToken`).
const PENDING_CURSOR: &str = "google-cal-pending";

/// What every cursor this adapter writes starts with, ahead of Google's `syncToken`. A cursor
/// without it is read as no cursor, so its calendar is synced afresh once. A change to how an event
/// is read does not change it: that raises `SyncScope::reader_version`.
///
/// - `v1;`: event ids name their calendar ([`cal_id`](crate::cal_id)). A delta on an older cursor
///   would store each changed event a second time beside its old id.
const CURSOR_VERSION: &str = "v1;";

/// The date window a calendar snapshot covers (`timeMin`/`timeMax`), which the engine names per
/// fetch ([`CalendarSync::sync_events`](engine_provider::CalendarSync::sync_events)).
#[derive(Debug, Clone, Copy)]
pub(crate) struct CalendarWindow {
    /// The inclusive lower bound (00:00:00 UTC of this date).
    pub start: CalendarDate,
    /// The exclusive upper bound (00:00:00 UTC of this date).
    pub end: CalendarDate,
}

impl CalendarWindow {
    /// A window spanning `[start, end)`.
    #[must_use]
    pub(crate) fn new(start: CalendarDate, end: CalendarDate) -> Self {
        Self { start, end }
    }
}

impl From<Horizon> for CalendarWindow {
    /// The whole UTC days covering `horizon` ([`Horizon::covering_dates`]): the window the
    /// engine names in
    /// [`CalendarSync::sync_events`](engine_provider::CalendarSync::sync_events).
    fn from(horizon: Horizon) -> Self {
        let (start, end) = horizon.covering_dates();
        Self::new(start, end)
    }
}

/// Fetches the account's calendars as a snapshot (`calendarList.list`), draining every
/// `nextPageToken` page.
pub(crate) async fn calendars(client: &GoogleClient) -> Result<Vec<Calendar>, GoogleError> {
    calendar_list(client)
        .await?
        .iter()
        .map(calendar_from_json)
        .collect()
}

/// Every `calendarList` entry as Google sent it, draining every `nextPageToken` page.
pub(crate) async fn calendar_list(client: &GoogleClient) -> Result<Vec<Value>, GoogleError> {
    let mut entries = Vec::new();
    let mut page: Option<String> = None;
    loop {
        let mut url = format!("{CALENDAR_BASE}/users/me/calendarList?maxResults=250");
        if let Some(token) = &page {
            use core::fmt::Write as _;
            let _ = write!(url, "&pageToken={}", encode_query_value(token));
        }
        let doc = client.get(&client.url(&url)).await?;
        entries.extend(array(&doc, "items", "calendarList")?.iter().cloned());
        match opt_str(&doc, "nextPageToken") {
            Some(token) => page = Some(token.to_owned()),
            None => break,
        }
    }
    Ok(entries)
}

/// The address the account's calendars schedule as: the id of its `primary` calendar
/// (`calendars.get`), which Google names after the account's own address.
pub(crate) async fn primary_calendar_address(client: &GoogleClient) -> Result<String, GoogleError> {
    let doc = client
        .get(&client.url(&format!("{CALENDAR_BASE}/calendars/primary")))
        .await?;
    Ok(req_str(&doc, "id")?.to_owned())
}

/// One page of events, plus the occurrence-level entries on it and the events it could not read.
///
/// The overrides ride beside the page rather than inside it because they cannot be applied
/// yet: an entry names its master by id, and the master may be on another page (see
/// [`cal_override`](crate::cal_override)).
#[derive(Debug)]
pub(crate) struct EventsPage {
    /// The masters and single events this page carried.
    pub(crate) page: SyncPage<Event>,
    /// The occurrence-level entries this page carried, unfolded.
    pub(crate) overrides: Vec<PendingOverride>,
    /// The events this page carried that could not be read. A series is one of them when its
    /// master or one of its occurrence-level entries could not be.
    pub(crate) unreadable: Vec<UnreadableItem>,
}

/// Fetches one page of the bound calendar's events via `events.list`. `window` bounds the
/// **initial** snapshot request only; a delta (`cursor`) and a continuation (`page`)
/// carry the server's tokens.
pub(crate) async fn events_page(
    client: &GoogleClient,
    calendar: &CalendarId,
    cursor: Option<&SyncState>,
    page: Option<&PageToken>,
    window: Option<CalendarWindow>,
) -> Result<EventsPage, GoogleError> {
    let token = cursor.and_then(|cursor| cursor.as_str().strip_prefix(CURSOR_VERSION));
    let kind = if token.is_none() {
        SyncKind::Snapshot
    } else {
        SyncKind::Delta
    };
    let doc = client
        .get(&page_url(client, calendar, token, page, window))
        .await?;
    // The response's top-level zone is the calendar's default, used for an endpoint that
    // omits its own timeZone.
    let default_zone = opt_str(&doc, "timeZone");

    let mut changed = Vec::new();
    let mut removed = Vec::new();
    let mut present = Vec::new();
    let mut overrides = Vec::new();
    let mut unreadable = Vec::new();
    let key = |entry| cal_id::key(calendar.key().as_str(), req_str(entry, "id")?);
    for entry in array(&doc, "items", "events.list")? {
        // An occurrence somebody changed or cancelled. It is not an object of its own to
        // this engine — it is an exception *of* its series — so it is collected here and
        // folded into that series once the pass is in.
        if entry.get("recurringEventId").is_some() {
            overrides.extend(readable(
                pending_override(entry, calendar, default_zone),
                || series_key(entry, calendar),
                &mut unreadable,
            )?);
            continue;
        }
        if opt_str(entry, "status") == Some("cancelled") {
            removed.push(key(entry)?);
            continue;
        }
        let read = event_from_json(entry, calendar, default_zone);
        let Some(event) = readable(read, || key(entry), &mut unreadable)? else {
            continue;
        };
        if kind == SyncKind::Snapshot {
            present.push(event.id.key().clone());
        }
        changed.push(event);
    }

    let next_page = opt_str(&doc, "nextPageToken").map(PageToken::new);
    let next_cursor = SyncState::new(match opt_str(&doc, "nextSyncToken").or(token) {
        Some(token) => format!("{CURSOR_VERSION}{token}"),
        None => PENDING_CURSOR.to_owned(),
    });
    Ok(EventsPage {
        overrides,
        unreadable,
        page: SyncPage {
            kind,
            changed,
            patched: Vec::new(),
            removed,
            present,
            next_page,
            next_cursor,
            total: None,
        },
    })
}

/// The `events.list` URL: a `pageToken` continuation, else a `syncToken` delta, else the
/// calendar's first request (`singleEvents=false`, optionally windowed by `timeMin`/`timeMax`).
fn page_url(
    client: &GoogleClient,
    calendar: &CalendarId,
    token: Option<&str>,
    page: Option<&PageToken>,
    window: Option<CalendarWindow>,
) -> String {
    // Encoded: a subscribed calendar's id carries a `#` (a holiday calendar's does), which
    // spliced raw would end the path and send the rest as a fragment.
    let base = format!(
        "{CALENDAR_BASE}/calendars/{}/events",
        encode_query_value(calendar.key().as_str())
    );
    if let Some(page) = page {
        return client.url(&format!(
            "{base}?pageToken={}",
            encode_query_value(page.as_str())
        ));
    }
    if let Some(token) = token {
        return client.url(&format!("{base}?syncToken={}", encode_query_value(token)));
    }
    let mut url = format!("{base}?singleEvents=false&maxResults=250");
    if let Some(window) = window {
        use core::fmt::Write as _;
        let _ = write!(
            url,
            "&timeMin={}T00:00:00Z&timeMax={}T00:00:00Z",
            window.start, window.end
        );
    }
    client.url(&url)
}

/// The named array field of a response, or a protocol error.
fn array<'a>(doc: &'a Value, key: &str, what: &str) -> Result<&'a Vec<Value>, GoogleError> {
    doc.get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| GoogleError::protocol(format!("{what} response had no {key} array")))
}

#[cfg(test)]
#[path = "cal_fetch_tests.rs"]
mod tests;
