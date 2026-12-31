//! Importing events into CalDAV calendars (the `import` feature, `providers.md` → "Import").
//!
//! Each event is one calendar object, stored by one `PUT`:
//!
//! - **It tells nobody.** The object goes through [`engine_ical::import_object`], which marks every
//!   `ORGANIZER` and `ATTENDEE`, overrides included, `SCHEDULE-AGENT=CLIENT` (RFC 6638 §7.1), so a
//!   server that schedules sends no invitation, reply or cancellation for it. Proven live against
//!   Stalwart with a control that does send (`tests/scheduling/import.rs`). It is offered only on a
//!   server that advertises `calendar-auto-schedule`, which RFC 6638 binds to honour the parameter
//!   (`CalDavProvider::calendar_importer`).
//! - **A `UID` the calendar holds is already there, never stored twice.** RFC 4791 §5.3.2.1 has the
//!   server refuse a second object with a `UID` (`no-uid-conflict`): Stalwart does with a `403` and
//!   Nextcloud with a `409`, each naming the existing object. SabreDAV's stock backend stores the
//!   duplicate (`docs/spec-deviations.md`, SABREDAV-1), and nothing a server says tells the two
//!   kinds apart, so every server's calendar is listed once for its `UID`s and the set kept
//!   (`uid_listing`), with a `calendar-query` per `UID` where the listing cannot be trusted. The
//!   refusals stay mapped too, for an object that appears after the listing.
//! - **A retry meets its own write.** The object is named after its `UID`
//!   ([`CalDavProvider::event_href`]) and created under `If-None-Match: *`, so a second attempt is
//!   refused `412`; the name is then read, and answered as already there only when the object there
//!   has this `UID`.
//! - **A throttle or a refused credential ends the batch**: the events after it are answered
//!   `not_sent` without a request, as every importer does (`providers.md` → "Import").
//! - **A refusal says whose it is**, by the one write classifier (`CalDavError::write_refusal`):
//!   the object's is `item_unavailable`, the calendar's (full, missing, read-only) is
//!   `ProviderError::refused_by_target`, and a throttle is a throttle.
//! - **The point of no return is the `PUT` going out**: a `PUT` that may have reached the server
//!   and got no answer of its own is "may be stored" (`CalDavError::after_write`).
//!
//! An event that changed at its source is stored over the copy by `dav_replace`, prepared the same
//! way.
//!
//! The import cursor is the calendar's `sync-token`, the token a `sync-collection` delta starts
//! from, or its CTag where the server has no report, in the form [`crate::ctag_sync`] reads.
//! Errors carry a class and an HTTP status, never what the server said
//! ([`CalDavError::content_free`]). What a `PUT`, a lookup and the calendar's properties answer is
//! read in `dav_import`, which the card importer shares.

use std::collections::BTreeMap;

use async_trait::async_trait;
use engine_core::{
    dav_href::DavHref,
    ids::{AccountId, CalendarId, EventId},
    sync::SyncState,
    version::{ETag, RevisionTokens},
};
use engine_ical::{ImportObject, import_object, object_uid};
use engine_provider::{
    ProviderError, ProviderResult,
    import::{
        CalendarImportLimits, CalendarImporter, EventImport, EventReplacement, ImportedEvent,
        ReplaceOutcome,
    },
};

use crate::{
    CalDavProvider,
    dav::MultiStatus,
    dav_ids::{DavCalendarId, DavEventId},
    dav_import::{PutAnswer, cursor_of, holder, max_size, name_held_by, read_put, settle},
    dav_replace::{replace, would_notify},
    epoch::wrap,
    error::CalDavError,
    request::{CALENDAR_IMPORT_PROPFIND, uid_query, uid_sync_report},
    target::Target,
    transport::{DavExecutor, DavMethod, Precondition, WriteRequest},
    uid_listing::{Held, MemberUid, is_there, list_uids},
};

/// The iCalendar media type an event is stored as.
const ICALENDAR: &str = "text/calendar; charset=utf-8";

#[async_trait]
impl CalendarImporter for CalDavProvider {
    async fn calendar_import_limits(
        &self,
        _account: &AccountId,
        calendar: &CalendarId,
    ) -> ProviderResult<CalendarImportLimits> {
        let props = properties(self.executor(), calendar)
            .await
            .map_err(|err| err.content_free("reading the calendar's limits"))?;
        Ok(limits_of(&props))
    }

    async fn import_cursor(
        &self,
        _account: &AccountId,
        calendar: &CalendarId,
    ) -> ProviderResult<SyncState> {
        let props = properties(self.executor(), calendar)
            .await
            .map_err(|err| err.content_free("reading the calendar's cursor"))?;
        cursor_of(&props)
            .map(|cursor| wrap(&cursor))
            .ok_or_else(|| {
                ProviderError::permanent(
                    "reading the calendar's cursor: it offers neither a sync-token nor a CTag",
                )
            })
    }

    async fn import_events(
        &self,
        _account: &AccountId,
        batch: &[EventImport],
    ) -> Vec<ProviderResult<ImportedEvent>> {
        // What this call has asked already, so a calendar whose limits cannot be read is asked
        // once per call, not once per event.
        let mut asked: BTreeMap<&CalendarId, CalendarImportLimits> = BTreeMap::new();
        let mut answers = Vec::with_capacity(batch.len());
        for event in batch {
            if !asked.contains_key(&event.calendar) {
                asked.insert(&event.calendar, self.limits_of(&event.calendar).await);
            }
            let answer = self.import_one(event, &asked[&event.calendar]).await;
            if settle(&mut answers, answer, batch.len()) {
                break;
            }
        }
        answers
    }

    async fn replace_events(
        &self,
        _account: &AccountId,
        batch: &[EventReplacement],
    ) -> Vec<ProviderResult<ReplaceOutcome>> {
        let mut answers = Vec::with_capacity(batch.len());
        for copy in batch {
            let answer = self.replace_one(copy).await;
            if settle(&mut answers, answer, batch.len()) {
                break;
            }
        }
        answers
    }
}

impl CalDavProvider {
    /// The limits of `calendar`: kept from the first read, or read now. A calendar whose limits
    /// cannot be read states none here, and is asked again for the next event; the server still
    /// refuses what it will not take, and that refusal answers the event.
    async fn limits_of(&self, calendar: &CalendarId) -> CalendarImportLimits {
        if let Some(kept) = self.import_limits.get(calendar.as_str()) {
            return kept;
        }
        match properties(self.executor(), calendar).await {
            Ok(props) => {
                let stated = limits_of(&props);
                self.import_limits.keep(calendar.as_str(), &stated);
                stated
            }
            Err(_) => CalendarImportLimits::new(),
        }
    }

    /// Stores one event over its copy (`dav_replace`). A server that schedules nothing has nobody
    /// to tell, so the copy is read only where one does.
    async fn replace_one(&self, copy: &EventReplacement) -> ProviderResult<ReplaceOutcome> {
        let object = silenced(&copy.event, self.limits_of(&copy.event.calendar).await)?;
        let href = DavEventId::incoming(&copy.key, &self.executor().href_context())
            .map_err(|err| err.content_free("replacing an imported event"))?;
        if self.capabilities.calendar_scheduling()
            && let Some(kept) = would_notify(self.executor(), href.href(), &object.uid).await?
        {
            return Ok(kept);
        }
        replace(
            self.executor(),
            href.href().clone(),
            &copy.last_seen,
            ICALENDAR,
            object.ical.as_str().to_owned(),
        )
        .await
    }

    /// Imports one event: prepare it, check what will be stored, look its `UID` up, then `PUT` it
    /// where nothing is.
    async fn import_one(
        &self,
        event: &EventImport,
        limits: &CalendarImportLimits,
    ) -> ProviderResult<ImportedEvent> {
        let object = silenced(event, *limits)?;
        let href = self
            .minted(&event.calendar, &object.uid)
            .map_err(|err| err.content_free("importing an event"))?;
        let collection = DavCalendarId::incoming(&event.calendar, &self.executor().href_context())
            .map_err(|err| err.content_free("importing an event"))?;
        let uid = object.uid.as_str();
        let holds = |data: &str| object_uid(data).is_ok_and(|held| held.as_str() == uid);
        let held = || {
            holder(
                self.executor(),
                collection.href(),
                uid_query(uid),
                "calendar-data",
                holds,
            )
        };
        let key = |href: DavHref| Some(EventId::from(DavEventId::from(href)));
        let listed = self
            .uid_listings
            .find(collection.href(), uid, || {
                list_uids(
                    self.executor(),
                    collection.href(),
                    uid_sync_report,
                    "calendar-data",
                    member_uid,
                )
            })
            .await?;
        match listed {
            Held::At(existing) => {
                if is_there(self.executor(), &existing).await? {
                    return Ok(ImportedEvent::existing(key(existing)));
                }
                self.uid_listings.forget(collection.href(), uid).await;
            }
            Held::Free => {}
            Held::Unknown => {
                if let Some(existing) = held().await? {
                    return Ok(ImportedEvent::existing(key(existing)));
                }
            }
        }
        let response = self
            .executor()
            .send_write(WriteRequest {
                method: DavMethod::Put,
                href: href.href().clone().into(),
                content_type: Some(ICALENDAR),
                precondition: Precondition::IfNoneMatch,
                body: object.ical.as_str().to_owned(),
            })
            .await
            .map_err(|err| err.content_free("importing an event"))?;
        let remember = async |at: &DavHref| self.uid_listings.add(collection.href(), uid, at).await;
        match read_put(self.executor(), href.href(), response).await {
            PutAnswer::Stored(stored) => {
                remember(&stored.at).await;
                Ok(ImportedEvent::created(
                    DavEventId::from(stored.at).into(),
                    stored.etag.map_or_else(RevisionTokens::none, |etag| {
                        RevisionTokens::from_etag(ETag::new(etag))
                    }),
                ))
            }
            PutAnswer::NameTaken => {
                name_held_by(self.executor(), href.href(), holds).await?;
                remember(href.href()).await;
                Ok(ImportedEvent::existing(Some(href.into())))
            }
            // Stalwart refuses a second `UID` with a `403`, Nextcloud with a `409`, both naming
            // the holder; one that named none is asked for.
            PutAnswer::HeldBy(Some(named)) => {
                remember(&named).await;
                Ok(ImportedEvent::existing(key(named)))
            }
            PutAnswer::HeldBy(None) => Ok(ImportedEvent::existing(
                held().await.ok().flatten().and_then(key),
            )),
            PutAnswer::Failed(err) => Err(err.refused_write("importing an event")),
        }
    }
}

/// `event` as it is stored: telling nobody, and inside `limits` at the size stored, parameters
/// added included.
fn silenced(event: &EventImport, limits: CalendarImportLimits) -> ProviderResult<ImportObject> {
    let object = import_object(event.ical.as_str()).map_err(|_| {
        ProviderError::item_unavailable(
            "importing an event: the object is not one event whose parties can be left to the \
             client",
        )
    })?;
    limits.check(&EventImport::new(
        object.ical.clone(),
        event.calendar.clone(),
    ))?;
    Ok(object)
}

/// What an event's data says of its `UID`: an object with no event (a task) holds none to
/// conflict with, and one with an event whose `UID` does not read cannot be said to.
fn member_uid(data: &str) -> MemberUid {
    match object_uid(data) {
        Ok(held) => MemberUid::Held(held.as_str().to_owned()),
        Err(_) if data.to_ascii_uppercase().contains("BEGIN:VEVENT") => MemberUid::Unreadable,
        Err(_) => MemberUid::Nobody,
    }
}

/// The calendar's import properties: its largest object and its contents marker.
async fn properties(
    exec: &dyn DavExecutor,
    calendar: &CalendarId,
) -> Result<MultiStatus, CalDavError> {
    let calendar = DavCalendarId::incoming(calendar, &exec.href_context())?;
    exec.send(
        DavMethod::Propfind,
        Target::Href(calendar.href()),
        "0",
        CALENDAR_IMPORT_PROPFIND.to_owned(),
    )
    .await?
    .into_multistatus()
}

/// What the calendar states of the objects it takes.
fn limits_of(props: &MultiStatus) -> CalendarImportLimits {
    match max_size(props) {
        Some(max) => CalendarImportLimits::new().with_max_event_size(max),
        None => CalendarImportLimits::new(),
    }
}

#[cfg(test)]
#[path = "calendar_import_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "calendar_import_refusal_tests.rs"]
mod refusal_tests;

#[cfg(test)]
#[path = "calendar_import_limits_tests.rs"]
mod limits_tests;

#[cfg(test)]
#[path = "calendar_replace_tests.rs"]
mod replace_tests;

#[cfg(test)]
#[path = "calendar_uid_listing_tests.rs"]
mod listing_tests;
