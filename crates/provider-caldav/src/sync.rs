//! CalDAV event sync via the `sync-collection` REPORT (RFC 6578).
//!
//! One REPORT is the whole primitive, followed across the pages a server cuts it into
//! (`sync_pages`): with an **empty** prior token it returns
//! every resource (a snapshot whose `present` set tombstones anything else); with
//! a held token it returns only the changed (`2xx`, carrying `calendar-data`) and
//! removed (`404`) resources (a delta). Either way the response carries the next
//! `sync-token`, which becomes the cursor. A server that rejects a stale token
//! (RFC 6578 §3.2 `valid-sync-token`) is recovered by re-running as a snapshot,
//! inside the adapter — the same self-healing the JMAP adapter does for
//! `cannotCalculateChanges`. A server that does not do the report is read through its CTag
//! instead (`ctag_sync`). A single resource that cannot be read is named
//! ([`ScopeSync::with_unreadable`]), never failing the whole pass.

use std::collections::BTreeSet;

use engine_core::{
    calendar::Event,
    dav_href::DavHref,
    error::FailureClass,
    ids::{CalendarId, EventId, ProviderKey},
    sync::{SyncState, SyncUpdate},
    version::{ETag, RevisionTokens, ScheduleTag},
};
use engine_ical::{holds_no_event, parse_calendar_object};
use engine_provider::{ScopeSync, UnreadableItem};

use crate::{
    ctag_sync::{CtagSync, Members, ctag_sync, is_ctag_cursor, refuses_sync_collection},
    dav::MultiStatus,
    dav_ids::{DavCalendarId, DavEventId, listed_key, removed_key},
    epoch::{Continuation, in_epoch},
    error::CalDavError,
    multiget::{Multigets, fill_bodies},
    request::{calendar_multiget_report, sync_collection_report},
    sync_pages::sync_report,
    transport::DavExecutor,
};

/// Syncs the events of one calendar collection since `cursor`, a cursor of this adapter's epoch
/// ([`crate::epoch`]). A cursor without the epoch is not continued: the pass is a full snapshot,
/// and one the server cannot give whole fails with nothing applied.
///
/// # Errors
///
/// Returns [`CalDavError`] on a transport/HTTP failure or a malformed response.
pub(crate) async fn sync_events(
    exec: &dyn DavExecutor,
    multigets: &Multigets,
    calendar: &DavCalendarId,
    cursor: Option<&SyncState>,
) -> Result<ScopeSync<Event>, CalDavError> {
    let continuation = Continuation::of(cursor);
    Ok(in_epoch(
        read_events(exec, multigets, calendar, continuation.inner.as_ref()).await?,
    ))
}

/// [`sync_events`], on the inner cursor.
async fn read_events(
    exec: &dyn DavExecutor,
    multigets: &Multigets,
    calendar: &DavCalendarId,
    cursor: Option<&SyncState>,
) -> Result<ScopeSync<Event>, CalDavError> {
    let collection = calendar.href();
    if is_ctag_cursor(cursor) {
        return by_ctag(exec, multigets, calendar, cursor).await;
    }
    let token = cursor.map_or("", SyncState::as_str);
    let mut snapshot = token.is_empty();
    let mut multistatus = match report(exec, collection, token).await {
        Ok(multistatus) if multistatus.sync_token.is_some() => multistatus,
        // A rejected sync-token forces a full re-read (RFC 6578 §3.2).
        Err(err) if !snapshot && err.failure_class() == FailureClass::NeedsResync => {
            snapshot = true;
            report(exec, collection, "").await?
        }
        Err(err) if !refuses_sync_collection(&err, snapshot) => return Err(err),
        // A refusal, or an answer without a sync-token: the server does not do the report.
        _ => return by_ctag(exec, multigets, calendar, cursor).await,
    };
    fill_bodies(
        exec,
        multigets,
        collection,
        &mut multistatus,
        "calendar-data",
        calendar_multiget_report,
    )
    .await?;

    // RFC 6578 §3.6: a sync-collection response MUST carry the next sync-token. The first
    // answer without one went to the CTag path, so only the re-read after a rejected token
    // gets here without it, and that is a protocol error, never coerced to "".
    let next_cursor = multistatus
        .sync_token
        .clone()
        .map(SyncState::new)
        .ok_or_else(|| CalDavError::protocol("sync-collection response had no sync-token"))?;
    Ok(build_sync(&multistatus, calendar, snapshot, next_cursor))
}

/// Syncs `calendar` through its CTag, as a snapshot whenever it moved.
async fn by_ctag(
    exec: &dyn DavExecutor,
    multigets: &Multigets,
    calendar: &DavCalendarId,
    cursor: Option<&SyncState>,
) -> Result<ScopeSync<Event>, CalDavError> {
    let sync = ctag_sync(
        exec,
        multigets,
        calendar.href(),
        cursor,
        Members::CalendarQuery,
        "calendar-data",
        calendar_multiget_report,
    )
    .await?;
    Ok(match sync {
        CtagSync::Unchanged(next) => {
            ScopeSync::new(SyncUpdate::delta(Vec::new(), Vec::new()), next)
        }
        CtagSync::Changed { members, next } => build_sync(&members, calendar, true, next),
    })
}

/// Issues the `sync-collection` REPORT, following the pages a server cuts it into.
async fn report(
    exec: &dyn DavExecutor,
    collection: &DavHref,
    token: &str,
) -> Result<MultiStatus, CalDavError> {
    sync_report(exec, collection, token, sync_collection_report).await
}

/// Turns the REPORT's responses into a snapshot or a delta ending in `next_cursor`.
///
/// Infallible: a member that cannot be read (no body even after the multiget, iCalendar that does
/// not parse, an href that does not) is named, under the href as listed where that is all there is.
/// A response without any href names nothing and is passed over. A member that holds a task or
/// another component beside the events is no event, so it is neither stored nor named.
fn build_sync(
    multistatus: &MultiStatus,
    calendar: &DavCalendarId,
    snapshot: bool,
    next_cursor: SyncState,
) -> ScopeSync<Event> {
    let public = CalendarId::from(calendar.clone());
    let mut changed = Vec::new();
    let mut removed = Vec::new();
    let mut present = BTreeSet::new();
    let mut stored = BTreeSet::new();
    let mut unreadable = Vec::new();
    for response in &multistatus.responses {
        if response.is_removed() {
            // A removal may cover several hrefs (RFC 4918 §14.16); tombstone each.
            removed.extend(response.listed.iter().filter_map(removed_key));
            continue;
        }
        // The collection's own entry is not a member.
        if response.is_entry_of(calendar.href()) {
            continue;
        }
        // A member the server listed is present whether or not it can be read: a snapshot's
        // `present` set is the store's "everything that exists server-side", and anything
        // missing from it is deleted locally, so an unreadable event must not be. CardDAV
        // keeps the same rule (`carddav_ops::contact_update`).
        present.extend(response.listed.iter().filter_map(listed_key));
        // A collection inside this one is listed with a trailing slash, and is no event.
        let members = || response.listed.iter().filter(|it| !it.raw.ends_with('/'));
        let mut name = |reason: &dyn core::fmt::Display| {
            let keys = members().filter_map(listed_key);
            unreadable.extend(keys.map(|key| UnreadableItem::new(key, reason)));
        };
        let Some(data) = response.props.get("calendar-data") else {
            name(&"listed without calendar-data");
            continue;
        };
        let Some(href) = response.member() else {
            name(&"the href cannot be read");
            continue;
        };
        let id = EventId::from(DavEventId::from(href.clone()));
        // A report that lists one id under two raw spellings keeps the first: the store holds one
        // row per id.
        if stored.contains(id.key()) {
            continue;
        }
        let mut event = match parse_calendar_object(data, id, public.clone()) {
            Ok(event) => event,
            Err(error) => {
                if !holds_no_event(data) {
                    name(&error);
                }
                continue;
            }
        };
        if let Some(etag) = response.props.get("getetag") {
            event.revisions = RevisionTokens::from_etag(ETag::new(etag));
        }
        if let Some(schedule_tag) = response.props.get("schedule-tag") {
            event.revisions.schedule_tag = Some(ScheduleTag::new(schedule_tag));
        }
        stored.insert(event.id.key().clone());
        changed.push(event);
    }
    // Of an id listed twice, the entry that was read stands: the multiget fills only one of them.
    unreadable.retain(|item: &UnreadableItem| !stored.contains(item.key()));
    let update = if snapshot {
        SyncUpdate::snapshot(changed, present)
    } else {
        SyncUpdate::delta(changed, without_listed(removed, &present))
    };
    ScopeSync::new(update, next_cursor).with_unreadable(unreadable)
}

/// Drops from a delta's `removed` every key the same report also lists as present.
///
/// Stalwart reports an href deleted and re-created between two syncs twice, a `404` and then a
/// `200` (STALWART-12 in `docs/spec-deviations.md`). The store applies upserts before
/// tombstones, so the stale `404` would tombstone the live resource. A `2xx` describes the
/// resource as the report was served, so it is the later word (the same call
/// `SyncUpdate::with_patched` makes for a patch beside a whole object). The order of the two
/// entries is deliberately ignored: the RFC blesses neither, and keeping a resource a server
/// still lists is the recoverable mistake, where a tombstone would lose it. The two are compared
/// as canonical hrefs, so a `404` in one spelling and a `200` in another still meet.
pub(crate) fn without_listed(
    removed: Vec<ProviderKey>,
    present: &BTreeSet<ProviderKey>,
) -> Vec<ProviderKey> {
    removed
        .into_iter()
        .filter(|key| !present.contains(key))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        test_support::{Replay, ok},
        transport::HttpResponse,
    };

    fn replay(responses: Vec<HttpResponse>) -> Replay {
        Replay::new(responses)
    }

    fn calendar() -> DavCalendarId {
        DavCalendarId::from(crate::test_support::dav(
            "/dav/cal/alice%40test.local/default/",
        ))
    }

    #[tokio::test]
    async fn initial_sync_is_a_snapshot_of_every_resource() {
        let exec = replay(vec![ok(include_str!("../tests/fixtures/sync-initial.xml"))]);
        let result = sync_events(&exec, &Multigets::default(), &calendar(), None)
            .await
            .unwrap();
        assert!(result.is_snapshot());
        assert_eq!(result.next_cursor.as_str(), "dav1:urn:stalwart:davsync:16");
        let SyncUpdate::Snapshot { objects, present } = &result.update else {
            panic!("expected a snapshot");
        };
        // Six resources (the collection self-response is skipped).
        assert_eq!(objects.len(), 6);
        assert_eq!(present.len(), 6);
        // Each event carries its ETag and is keyed by its href.
        let oneoff = objects
            .iter()
            .find(|e| e.uid.as_str() == "oneoff-2001@test.local")
            .unwrap();
        assert!(oneoff.revisions.etag.is_some());
        assert!(oneoff.id.as_str().ends_with("oneoff-2001.ics"));
    }

    #[tokio::test]
    async fn a_scheduling_resource_keeps_its_schedule_tag_beside_the_etag() {
        let fixture = include_str!("../tests/fixtures/sync-initial.xml").replace(
            "<D:getetag>&quot;1532521015&quot;</D:getetag>",
            "<D:getetag>&quot;1532521015&quot;</D:getetag><A:schedule-tag>&quot;sched-3&quot;</A:schedule-tag>",
        );
        let result = sync_events(
            &replay(vec![ok(&fixture)]),
            &Multigets::default(),
            &calendar(),
            None,
        )
        .await
        .unwrap();
        let SyncUpdate::Snapshot { objects, .. } = result.update else {
            panic!("expected snapshot");
        };
        let meeting = objects
            .iter()
            .find(|event| event.uid.as_str() == "meeting-2003@test.local")
            .unwrap();
        assert_eq!(
            meeting
                .revisions
                .schedule_tag
                .as_ref()
                .map(ScheduleTag::as_str),
            Some("\"sched-3\"")
        );
        assert!(meeting.revisions.etag.is_some());
    }

    #[tokio::test]
    async fn held_token_yields_an_empty_delta() {
        let exec = replay(vec![ok(include_str!("../tests/fixtures/sync-noop.xml"))]);
        let cursor = SyncState::new("dav1:urn:stalwart:davsync:16");
        let result = sync_events(&exec, &Multigets::default(), &calendar(), Some(&cursor))
            .await
            .unwrap();
        assert!(!result.is_snapshot());
        let SyncUpdate::Delta {
            changed, removed, ..
        } = &result.update
        else {
            panic!("expected a delta");
        };
        assert_eq!(changed.as_slice(), []);
        assert_eq!(removed.as_slice(), []);
    }

    #[tokio::test]
    async fn delta_reports_changed_and_removed_resources() {
        let body = "<D:multistatus xmlns:D=\"DAV:\" xmlns:A=\"urn:ietf:params:xml:ns:caldav\"><D:response><D:href>/dav/cal/alice%40test.local/default/oneoff-2001.ics</D:href><D:propstat><D:prop><D:getetag>\"v2\"</D:getetag><A:calendar-data><![CDATA[BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:oneoff-2001@test.local\nDTSTART;TZID=Europe/Amsterdam:20260318T100000\nDTEND;TZID=Europe/Amsterdam:20260318T120000\nSUMMARY:Rescheduled\nEND:VEVENT\nEND:VCALENDAR]]></A:calendar-data></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response><D:response><D:href>/dav/cal/alice%40test.local/default/gone.ics</D:href><D:status>HTTP/1.1 404 Not Found</D:status></D:response><D:sync-token>urn:stalwart:davsync:17</D:sync-token></D:multistatus>";
        let exec = replay(vec![ok(body)]);
        let cursor = SyncState::new("dav1:urn:stalwart:davsync:16");
        let result = sync_events(&exec, &Multigets::default(), &calendar(), Some(&cursor))
            .await
            .unwrap();
        let SyncUpdate::Delta {
            changed, removed, ..
        } = &result.update
        else {
            panic!("expected a delta");
        };
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0].title, "Rescheduled");
        assert_eq!(removed.len(), 1);
        assert!(removed[0].as_str().ends_with("gone.ics"));
        assert_eq!(result.next_cursor.as_str(), "dav1:urn:stalwart:davsync:17");
    }

    #[tokio::test]
    async fn a_resource_removed_then_listed_again_stays_changed() {
        // Stalwart reports an href deleted and re-created between two syncs twice in one
        // report: first as a 404, then as a 200. The 200 is the later word.
        let readded = "/dav/cal/alice%40test.local/default/readd-check.ics";
        let body = format!(
            "<D:multistatus xmlns:D=\"DAV:\" xmlns:A=\"urn:ietf:params:xml:ns:caldav\"><D:response><D:href>{readded}</D:href><D:status>HTTP/1.1 404 Not Found</D:status></D:response><D:response><D:href>{readded}</D:href><D:propstat><D:prop><D:getetag>\"v2\"</D:getetag><A:calendar-data><![CDATA[BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:readd@test.local\nDTSTART:20260318T100000Z\nDTEND:20260318T110000Z\nSUMMARY:Again\nEND:VEVENT\nEND:VCALENDAR]]></A:calendar-data></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response><D:sync-token>urn:stalwart:davsync:17</D:sync-token></D:multistatus>"
        );
        let exec = replay(vec![ok(&body)]);
        let cursor = SyncState::new("dav1:urn:stalwart:davsync:16");
        let result = sync_events(&exec, &Multigets::default(), &calendar(), Some(&cursor))
            .await
            .unwrap();
        let SyncUpdate::Delta {
            changed, removed, ..
        } = &result.update
        else {
            panic!("expected a delta");
        };
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0].title, "Again");
        assert_eq!(removed.as_slice(), []);
    }

    #[tokio::test]
    async fn a_rejected_token_recovers_with_a_snapshot() {
        let rejected = HttpResponse {
            status: 409,
            body: "<D:error xmlns:D=\"DAV:\"><D:valid-sync-token/></D:error>".to_owned(),
            location: None,
            etag: None,
            dav: None,
            retry_after: None,
        };
        let exec = replay(vec![
            rejected,
            ok(include_str!("../tests/fixtures/sync-initial.xml")),
        ]);
        let cursor = SyncState::new("dav1:stale-token");
        let result = sync_events(&exec, &Multigets::default(), &calendar(), Some(&cursor))
            .await
            .unwrap();
        // The stale delta became a full snapshot, so stale rows get tombstoned.
        assert!(result.is_snapshot());
    }

    #[tokio::test]
    async fn a_server_without_sync_collection_or_a_ctag_is_an_error() {
        // An answer without the sync-token RFC 6578 requires sends the pass to the CTag, and a
        // collection with no CTag either has nothing to sync by: an error, not a cursor of "".
        let body = "<D:multistatus xmlns:D=\"DAV:\"></D:multistatus>";
        let exec = replay(vec![ok(body), ok(body)]);
        let result = sync_events(&exec, &Multigets::default(), &calendar(), None).await;
        assert!(matches!(result, Err(CalDavError::Protocol(_))));
    }

    #[tokio::test]
    async fn a_resource_with_an_empty_href_is_skipped_not_fatal() {
        // One response carries calendar-data but no <href> (malformed); a valid
        // resource follows. The bad one is skipped, the valid one synced — the
        // whole pass must not fail.
        let body = "<D:multistatus xmlns:D=\"DAV:\" xmlns:A=\"urn:ietf:params:xml:ns:caldav\"><D:response><D:propstat><D:prop><A:calendar-data><![CDATA[BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:nohref@x\nDTSTART;TZID=Europe/Amsterdam:20260318T100000\nEND:VEVENT\nEND:VCALENDAR]]></A:calendar-data></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response><D:response><D:href>/dav/cal/alice%40test.local/default/ok.ics</D:href><D:propstat><D:prop><A:calendar-data><![CDATA[BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:ok@x\nDTSTART;TZID=Europe/Amsterdam:20260318T100000\nSUMMARY:Kept\nEND:VEVENT\nEND:VCALENDAR]]></A:calendar-data></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response><D:sync-token>urn:stalwart:davsync:18</D:sync-token></D:multistatus>";
        let exec = replay(vec![ok(body)]);
        let result = sync_events(&exec, &Multigets::default(), &calendar(), None)
            .await
            .unwrap();
        let SyncUpdate::Snapshot { objects, .. } = &result.update else {
            panic!("expected a snapshot");
        };
        assert_eq!(objects.len(), 1, "the empty-href resource is skipped");
        assert_eq!(objects[0].title, "Kept");
        assert_eq!(result.unreadable(), [], "nothing names it");
    }
}
