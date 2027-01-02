//! Calendar-list and event snapshot/delta fetch + paging for the Graph calendar
//! provider.
//!
//! Events sync through `calendarView/delta` — the one Graph calendar endpoint with a
//! real windowed delta (`graph.md`). It returns the series **master** (with
//! `patternedRecurrence`), standalone **single** events, the server's pre-expanded
//! **occurrences**, and per-instance **exceptions**. The engine stores a master + rule
//! and expands locally, so an `occurrence` is dropped and an `exception` is set aside as
//! an override of its series ([`cal_override`](crate::cal_override)) rather than stored as
//! an object of its own. A `@removed` entry is an inline tombstone, reusing the mail delta
//! machinery.
//!
//! # A series master costs one more request, and is read in its own zone
//!
//! Two things a series needs are absent from the delta, both measured: an occurrence the
//! user **removed** appears only in the master's `cancelledOccurrences`, and a `$select`
//! naming it is silently dropped from any collection response (and would starve the
//! normalizer besides). So each `seriesMaster` on a page is re-read on its own — and that
//! read carries `Prefer: outlook.timezone` set to the series' **own**
//! `originalStartTimeZone` rather than the display zone, because Graph names an occurrence
//! by its date in the authoring zone and that name does not follow the header. Reading the
//! master in the same zone is what makes the override keys line up; the reasoning is in
//! [`cal_override`](crate::cal_override).

use engine_core::{
    calendar::{Calendar, Event},
    ids::{CalendarId, ProviderKey},
    sync::SyncState,
    time::{CalendarDate, Horizon, resolve_zone_name},
};
use engine_provider::{PageToken, SyncKind, SyncPage, UnreadableItem, readable};
use futures_util::{StreamExt, TryStreamExt, stream};
use serde_json::Value;

use crate::{
    cal_normalize::{calendar_from_json, event_from_json},
    cal_override::{self, PendingOverride},
    cal_utc, cal_zone,
    error::GraphError,
    json::{bool_field, opt_str, req_str, wrap_id},
    transport::GraphClient,
};

/// How many series masters are re-read at once. A first sync meets every recurring event
/// in the window, and serializing those reads would show up as a slow first calendar sync;
/// the cap keeps the burst polite (the same trade `provider-google` makes per message).
const MAX_CONCURRENT_MASTER_READS: usize = 8;

/// The cursor of a snapshot page without an `@odata.deltaLink`. The pass takes the last page's, so
/// this is stored when Graph ends a snapshot without a link, and [`delta_link`](crate::delta_link)
/// reads it as no cursor: the next pass is a snapshot again.
const PENDING_CURSOR: &str = "graph-cal-pending";

/// The date window a calendar sync covers: `calendarView` requires an explicit range,
/// and the returned `deltaLink` encodes it, so it is applied only to the request that opens a
/// cursor. The engine names it per fetch
/// ([`CalendarSync::sync_events`](engine_provider::CalendarSync::sync_events)).
#[derive(Debug, Clone, Copy)]
pub(crate) struct CalendarWindow {
    /// The inclusive lower bound (00:00:00 UTC of this date).
    pub start: CalendarDate,
    /// The exclusive upper bound (00:00:00 UTC of this date).
    pub end: CalendarDate,
}

impl CalendarWindow {
    /// A window spanning `[start, end)` — the date range `calendarView` covers.
    #[must_use]
    pub(crate) fn new(start: CalendarDate, end: CalendarDate) -> Self {
        Self { start, end }
    }

    /// Whether `calendarView/delta` opens a cursor over this window: one that ends at most
    /// [`MAX_WINDOW_YEARS`] calendar years after it starts. Graph answers a wider one with
    /// `500 ErrorInternalServerError`, the class of a passing fault, so it is refused before
    /// it is sent. From 29 February the last day is 28 February a hundred years on, which has
    /// no 29th.
    #[must_use]
    pub(crate) fn opens(self) -> bool {
        let latest = (
            self.start.year() + MAX_WINDOW_YEARS,
            self.start.month(),
            self.start.day(),
        );
        (self.end.year(), self.end.month(), self.end.day()) <= latest
    }
}

/// The most calendar years one `calendarView/delta` window spans (`graph.md`, "Calendar").
pub(crate) const MAX_WINDOW_YEARS: i32 = 100;

impl From<Horizon> for CalendarWindow {
    /// The whole UTC days covering `horizon` ([`Horizon::covering_dates`]): the window the
    /// engine names in
    /// [`CalendarSync::sync_events`](engine_provider::CalendarSync::sync_events).
    fn from(horizon: Horizon) -> Self {
        let (start, end) = horizon.covering_dates();
        Self::new(start, end)
    }
}

/// Fetches the account's calendars as a snapshot (`GET /me/calendars`), draining every
/// `@odata.nextLink` page.
pub(crate) async fn calendars(client: &GraphClient) -> Result<Vec<Calendar>, GraphError> {
    let mut calendars = Vec::new();
    let mut url = client.url("/calendars?$top=100");
    loop {
        let doc = client.get(&url).await?;
        for calendar in value_array(&doc, "calendars")? {
            calendars.push(calendar_from_json(calendar)?);
        }
        match odata_link(&doc, "@odata.nextLink") {
            Some(next) => url = next,
            None => break,
        }
    }
    Ok(calendars)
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
    /// master, its re-read or one of its exceptions could not be.
    pub(crate) unreadable: Vec<UnreadableItem>,
}

/// Fetches one page of the bound calendar's events via `calendarView/delta`. `window`
/// bounds the **initial** request; a continuation follows the server's link (which
/// encodes the window). `display_zone` (an IANA name) rides a `Prefer: outlook.timezone`
/// header so Graph returns each event's wall clock in that zone rather than UTC — a
/// zoneless UTC reading expands a recurring master DST-incorrectly
/// (`calendar-semantics.md`). Graph gives most entries in UTC all the same; they are put in that
/// zone first ([`cal_zone::read_as_asked`]). The same header asks for each body as text, Exchange's
/// own rendering of the whole of it ([`delta_prefer`]). It must be re-sent on every request
/// (headers are not encoded in the deltaLink). A series master is then re-read in its own
/// authoring zone (see this module's header).
pub(crate) async fn events_page(
    client: &GraphClient,
    calendar: &CalendarId,
    cursor: Option<&SyncState>,
    page: Option<&PageToken>,
    window: CalendarWindow,
    display_zone: &str,
) -> Result<EventsPage, GraphError> {
    let kind = if cursor.is_none() {
        SyncKind::Snapshot
    } else {
        SyncKind::Delta
    };
    let mut doc = client
        .get_with_prefer(
            &page_url(client, calendar, cursor, page, window),
            Some(&delta_prefer(display_zone)),
        )
        .await?;
    let entries = doc.get_mut("value").and_then(Value::as_array_mut);
    for entry in entries.into_iter().flatten() {
        cal_zone::read_as_asked(entry, display_zone);
    }

    let mut changed = Vec::new();
    let mut removed = Vec::new();
    let mut overrides = Vec::new();
    let mut masters = Vec::new();
    let mut unreadable = Vec::new();
    for entry in value_array(&doc, "calendarView delta")? {
        if entry.get("@removed").is_some() {
            removed.push(entry_key(entry)?);
            continue;
        }
        match entry.get("type").and_then(Value::as_str) {
            // Server-expanded; the engine re-expands the master itself, so it is dropped.
            Some("occurrence") => {}
            // An occurrence somebody changed. Not an object of its own to this engine —
            // it is an exception *of* its series — so it is folded in once the pass is in.
            Some("exception") => overrides.extend(readable(
                cal_override::pending_override(entry),
                || cal_override::series_key(entry),
                &mut unreadable,
            )?),
            // Deferred: it needs a second request, which the whole page then runs at once.
            Some("seriesMaster") => masters.push(entry.clone()),
            _ => changed.extend(readable(
                event_from_json(entry, calendar),
                || entry_key(entry),
                &mut unreadable,
            )?),
        }
    }
    for (key, read) in read_masters(client, calendar, masters, display_zone).await? {
        if let Some((event, cancelled)) = readable(read, || Ok(key), &mut unreadable)? {
            changed.push(event);
            overrides.extend(cancelled);
        }
    }

    let present = if kind == SyncKind::Snapshot {
        changed.iter().map(|e| e.id.key().clone()).collect()
    } else {
        Vec::new()
    };
    let next_page = odata_link(&doc, "@odata.nextLink").map(PageToken::new);
    let next_cursor = match odata_link(&doc, "@odata.deltaLink") {
        Some(delta) => SyncState::new(delta),
        None => cursor
            .cloned()
            .unwrap_or_else(|| SyncState::new(PENDING_CURSOR)),
    };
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

/// Graph's name for UTC in `originalStartTimeZone`.
pub(crate) const GRAPH_UTC: &str = "tzone://Microsoft/Utc";

/// A series master with the occurrences it says were removed, or why it cannot be read.
type ReadMaster = Result<(Event, Vec<PendingOverride>), GraphError>;

/// Re-reads each series master in its own zone, up to [`MAX_CONCURRENT_MASTER_READS`] at a
/// time, returning each by its key. A request that fails fails them all; a series that came and
/// cannot be read is its own.
async fn read_masters(
    client: &GraphClient,
    calendar: &CalendarId,
    masters: Vec<Value>,
    display_zone: &str,
) -> Result<Vec<(ProviderKey, ReadMaster)>, GraphError> {
    stream::iter(masters)
        .map(|entry| async move { read_master(client, calendar, entry, display_zone).await })
        .buffered(MAX_CONCURRENT_MASTER_READS)
        .try_collect()
        .await
}

/// Re-reads one series master's start, end and `cancelledOccurrences` in the zone the
/// series was authored in.
///
/// The re-read start/end **replace** the delta's, so the stored master and the ids Graph
/// names its occurrences by share one zone — without which a series authored outside the
/// display zone keys its overrides on the wrong day
/// ([`cal_override`](crate::cal_override)). They are merged into the delta entry rather
/// than applied to the projection, so the raw payload preserved beside it says the same
/// thing the projection does.
async fn read_master(
    client: &GraphClient,
    calendar: &CalendarId,
    entry: Value,
    display_zone: &str,
) -> Result<(ProviderKey, ReadMaster), GraphError> {
    let key = entry_key(&entry)?;
    // A series with no authoring zone of its own has nothing to disagree with the display
    // zone, so the header the rest of the pass uses stands. One authored in a zone with no name
    // a reader can place (a legacy `tzone://Microsoft/Custom`) cannot be asked for: Graph
    // refuses `Prefer` naming it (`400 TimeZoneNotSupportedException`, measured), which would
    // fail the whole pass. It is read in UTC, which Graph answers exactly, and is the series in
    // UTC when its first occurrence is on the same date there ([`cal_utc`]), with the zone it
    // was authored in as `source_zone`. Otherwise its pattern and occurrence ids, in a zone
    // nothing here can read, would be drawn on the wrong days, so it keeps that zone's name: the
    // expander refuses it (`UnsupportedZone`) and the sync report lists it as unexpandable.
    // Graph's own name for UTC is a placeable zone: the header takes it (measured).
    let own = opt_str(&entry, "originalStartTimeZone")
        .map(|zone| if zone == GRAPH_UTC { "UTC" } else { zone });
    let unplaceable = own
        .filter(|zone| !resolve_zone_name(zone).is_ok_and(|zone| zone.is_iana()))
        .map(str::to_owned);
    let zone = match (&unplaceable, own) {
        (Some(_), _) => "UTC",
        (None, Some(zone)) => zone,
        (None, None) => display_zone,
    }
    .to_owned();
    let doc = client
        .get_with_prefer(
            &client.url(&format!(
                "/events/{}?$select=start,end,cancelledOccurrences",
                key.as_str()
            )),
            Some(&prefer(&zone)),
        )
        .await?;
    let read = merge_master(calendar, &key, entry, &doc, unplaceable.as_deref());
    Ok((key, read))
}

/// The series `entry` listed, with its start, end and removed occurrences from `doc`, its
/// re-read: in UTC where its authoring zone is `unplaceable`.
fn merge_master(
    calendar: &CalendarId,
    key: &ProviderKey,
    mut entry: Value,
    doc: &Value,
    unplaceable: Option<&str>,
) -> ReadMaster {
    // An all-day series has no zone to read in: its own dates stand, and a UTC midnight would
    // be the day before east of UTC.
    let all_day = bool_field(&entry, "isAllDay");
    let in_utc = unplaceable.is_some() && !all_day && cal_utc::same_date_in_utc(&entry, doc);
    for endpoint in ["start", "end"] {
        if all_day && unplaceable.is_some() {
            break;
        }
        if let Some(value) = doc.get(endpoint) {
            entry[endpoint] = value.clone();
            if let (Some(own), false) = (unplaceable, in_utc) {
                entry[endpoint]["timeZone"] = own.into();
            }
        }
    }
    let mut event = event_from_json(&entry, calendar)?;
    if let (Some(own), true) = (unplaceable, in_utc) {
        event.source_zone = Some(
            resolve_zone_name(own).map_err(|e| GraphError::protocol(format!("bad zone: {e}")))?,
        );
    }
    Ok((event, cal_override::cancellations(key, doc)?))
}

/// The `Prefer` header value asking Graph for wall clocks in `zone`.
fn prefer(zone: &str) -> String {
    format!("outlook.timezone=\"{zone}\"")
}

/// The `Prefer` header value for a delta page: wall clocks in `zone`, and each body as text.
///
/// Without the second, an HTML body reaches the description only as `bodyPreview`, which
/// Graph cuts at 255 characters. A notes edit written back from that loses the rest, and on a
/// Teams meeting it loses the meeting too: Exchange keeps `isOnlineMeeting` only while the
/// body still holds Teams' block (measured on a work tenant). Read as text, the body is whole
/// and every link keeps its target as `label<url>`, so the edit the host writes back keeps
/// the block.
fn delta_prefer(zone: &str) -> String {
    format!("{}, outlook.body-content-type=\"text\"", prefer(zone))
}

/// The URL for the next page: a `@odata.nextLink` continuation, else the delta `cursor`,
/// else the calendar's first `calendarView/delta` call carrying the window.
fn page_url(
    client: &GraphClient,
    calendar: &CalendarId,
    cursor: Option<&SyncState>,
    page: Option<&PageToken>,
    window: CalendarWindow,
) -> String {
    if let Some(page) = page {
        page.as_str().to_owned()
    } else if let Some(cursor) = cursor {
        cursor.as_str().to_owned()
    } else {
        client.url(&format!(
            "/calendars/{}/calendarView/delta?startDateTime={}T00:00:00Z&endDateTime={}T00:00:00Z",
            calendar.key().as_str(),
            window.start,
            window.end
        ))
    }
}

/// The `value` array of a Graph collection response, or a protocol error.
fn value_array<'a>(doc: &'a Value, what: &str) -> Result<&'a Vec<Value>, GraphError> {
    doc.get("value")
        .and_then(Value::as_array)
        .ok_or_else(|| GraphError::protocol(format!("{what} response had no value array")))
}

/// The `ProviderKey` of a delta entry (its `id`).
fn entry_key(entry: &Value) -> Result<ProviderKey, GraphError> {
    wrap_id(ProviderKey::new(req_str(entry, "id")?), "event id")
}

/// An `@odata.*` link field as an owned absolute URL.
fn odata_link(doc: &Value, key: &str) -> Option<String> {
    doc.get(key).and_then(Value::as_str).map(str::to_owned)
}

#[cfg(test)]
#[path = "cal_fetch_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "cal_fetch_utc_tests.rs"]
mod utc_tests;
