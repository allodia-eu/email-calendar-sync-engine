//! `CalDavProvider` tests: scope/capability wiring and the **full offline sync
//! loop** — the real provider (with a fake executor replaying captured Stalwart
//! transcripts) driven through `engine_sync::sync_calendar` into a real
//! `SqliteStore`, asserting the seed normalizes, the master+override folds, and
//! occurrences materialize. This is the CalDAV analogue of `provider-jmap`'s
//! `live_sync`, but deterministic and Docker-free.

use core::time::Duration;

use engine_core::{
    calendar::{Calendar, Event},
    ids::{AccountId, CalendarId, ProviderKey},
    sync::SyncScope,
    time::TimeZoneId,
    version::CollectionTag,
};
use engine_provider::{IgnoreConnectSteps, Provider};
use engine_recurrence::Horizon;
use engine_store::{ManualClock, StoreRead, WorkerId};
use engine_sync::{IgnoreCommits, sync_calendar};
use serde::de::DeserializeOwned;
use store_sqlite::SqliteStore;

use super::*;
use crate::{
    href::{collection_href, redirect_href, resolve_reference},
    test_support::{Replay, ok, options},
};

/// Replays `bodies` as `207`s, with the connect-time `OPTIONS` spliced in after the
/// discovery `PROPFIND` that consumes the first one.
///
/// Every `connect` below runs the RFC 6638 scheduling probe, so splicing it here keeps
/// each test's list about the requests *that test* is exercising. It answers with a `DAV:`
/// header carrying no `calendar-auto-schedule`, so the fixture provider is a plain CalDAV
/// server unless a test asks for otherwise — the conservative default, since claiming
/// scheduling nobody performs is the failure this capability exists to prevent.
fn replay(bodies: &[&str]) -> Replay {
    let mut responses = vec![ok(bodies[0]), options(Some("1, 3, calendar-access"))];
    responses.extend(bodies[1..].iter().copied().map(ok));
    Replay::new(responses)
}

const PRINCIPAL: &str = include_str!("../tests/fixtures/principal.xml");
const HOME: &str = include_str!("../tests/fixtures/calendar-home.xml");
const SYNC_INITIAL: &str = include_str!("../tests/fixtures/sync-initial.xml");

async fn connect(exec: Replay) -> CalDavProvider {
    CalDavProvider::with_executor(Box::new(exec), "/.well-known/caldav", &IgnoreConnectSteps)
        .await
        .expect("discovery")
}

/// The seed's one calendar, as the home listing names it.
fn default_calendar() -> CalendarId {
    CalendarId::try_from("/dav/cal/alice%40test.local/default/").unwrap()
}

async fn load<T: DeserializeOwned>(
    store: &SqliteStore<ManualClock>,
    scope: &SyncScope,
    key: &ProviderKey,
) -> T {
    let payload = store
        .object_payload(scope, key)
        .await
        .unwrap()
        .expect("object present");
    serde_json::from_value(payload).expect("deserialize stored object")
}

#[test]
fn a_calendar_is_named_by_its_collection_href_alone() {
    // An absolute collection path is used verbatim, with its trailing slash.
    assert_eq!(collection_href("/shared/team").unwrap(), "/shared/team/");
    // A full-URL href (as some servers return) passes through unchanged.
    assert_eq!(
        collection_href("https://dav.example.com/cal/x/").unwrap(),
        "https://dav.example.com/cal/x/"
    );
    // A bare name would be a second spelling of a listed calendar, with a scope of its own.
    assert!(collection_href("work").is_err());
}

/// Stalwart names its principal at `/dav/cal/` but answers the address set only on the
/// principal itself, so the provider asks the principal when a host asks it.
#[tokio::test]
async fn the_calendar_user_addresses_come_from_the_principal() {
    let provider = connect(replay(&[
        PRINCIPAL,
        include_str!("../tests/fixtures/principal-addresses.xml"),
    ]))
    .await;
    let account = AccountId::try_from("a").unwrap();
    assert_eq!(
        provider.calendar_user_addresses(&account).await.unwrap(),
        CalendarUserAddresses::Known(vec!["alice@test.local".to_owned()])
    );
}

#[tokio::test]
async fn exposes_dav_scopes_and_the_calendar_capabilities() {
    let provider = connect(replay(&[PRINCIPAL])).await;
    let account = AccountId::try_from("a").unwrap();

    // CalDAV does calendar read/sync **and** writes over the same HTTP transport;
    // it does no mail.
    assert!(provider.connection_info().capabilities.calendars());
    assert!(provider.connection_info().capabilities.calendar_writes());
    assert!(provider.connection_info().capabilities.conference_writes());
    assert!(!provider.connection_info().capabilities.mail());
    assert!(!provider.connection_info().capabilities.submission());

    assert_eq!(
        provider.calendar_scope(&account),
        SyncScope::DavCollectionList {
            account: account.clone()
        }
    );
    // Each calendar's events sync under a scope keyed by that calendar's href.
    for href in [
        "/dav/cal/alice%40test.local/default/",
        "/dav/cal/alice%40test.local/work/",
    ] {
        match provider.event_scope(&account, &CalendarId::try_from(href).unwrap()) {
            SyncScope::DavCollection { collection, .. } => assert_eq!(collection.as_str(), href),
            other => panic!("expected a DavCollection scope, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn scheduling_is_discovered_at_connect_rather_than_implied_by_the_rsvp_verb() {
    // The whole point of the capability: two servers that answer discovery identically
    // and differ only in their RFC 6638 `OPTIONS` token produce providers that both
    // advertise `calendar_rsvp` and disagree about whether anyone will hear the answer.
    let plain = connect(Replay::new(vec![
        ok(PRINCIPAL),
        options(Some("1, 3, calendar-access")),
    ]))
    .await;
    assert!(
        plain
            .connection_info()
            .capabilities
            .calendar_rsvp()
            .is_some()
    );
    assert!(!plain.connection_info().capabilities.calendar_scheduling());

    let auto = connect(Replay::new(vec![
        ok(PRINCIPAL),
        options(Some("1, 3, calendar-access, calendar-auto-schedule")),
    ]))
    .await;
    assert!(
        auto.connection_info()
            .capabilities
            .calendar_rsvp()
            .is_some()
    );
    assert!(auto.connection_info().capabilities.calendar_scheduling());
}

// One cohesive end-to-end flow (discover → list calendars → sync events → assert
// normalization + occurrences); splitting it would obscure the single scenario.
#[tokio::test]
async fn calendar_sync_loop_normalizes_folds_and_expands_the_seed() {
    let provider = connect(replay(&[PRINCIPAL, HOME, SYNC_INITIAL])).await;
    let store =
        SqliteStore::open_in_memory(ManualClock::new("2026-06-20T00:00:00Z".parse().unwrap()))
            .expect("store");
    let account = AccountId::try_from("caldav-acct").unwrap();
    let horizon = Horizon::new(
        "2026-01-01T00:00:00Z".parse().unwrap(),
        "2027-01-01T00:00:00Z".parse().unwrap(),
    )
    .unwrap();
    let host_zone = TimeZoneId::iana("Europe/Amsterdam").unwrap();

    sync_calendar(
        &provider,
        &store,
        &account,
        WorkerId::new("t"),
        Duration::from_mins(5),
        horizon,
        &host_zone,
        &IgnoreCommits,
    )
    .await
    .expect("sync_calendar");

    // ---- Calendars: the one default collection, applied as a container. ----
    let calendar_scope = provider.calendar_scope(&account);
    let calendar_keys = store.object_keys(&calendar_scope).await.unwrap();
    assert_eq!(calendar_keys.len(), 1);
    let calendar: Calendar = load(&store, &calendar_scope, &calendar_keys[0]).await;
    assert_eq!(calendar.name, "Stalwart Calendar (alice@test.local)");

    // ---- Events: six seed resources, each a member of the listed calendar. ----
    let event_scope = provider.event_scope(&account, &calendar.id);
    assert_eq!(
        store.collection_tag(&event_scope).await.unwrap(),
        Some(CollectionTag::new("urn:stalwart:davsync:16")),
        "the listing's sync-token is recorded with the calendar's event cursor",
    );
    let event_keys = store.object_keys(&event_scope).await.unwrap();
    assert_eq!(event_keys.len(), 6, "six seed resources stored");

    let mut events = Vec::new();
    for key in &event_keys {
        events.push(load::<Event>(&store, &event_scope, key).await);
    }
    assert!(
        events.iter().all(|e| e.calendars.contains(&calendar.id)),
        "every event references the listed calendar (referential integrity)"
    );

    // The meeting normalized its merged participants and the conference.
    let meeting = events
        .iter()
        .find(|e| e.uid.as_str() == "meeting-2003@test.local")
        .unwrap();
    assert_eq!(meeting.participants.len(), 3);
    let virtual_event = events
        .iter()
        .find(|e| e.uid.as_str() == "virtual-2004@test.local")
        .unwrap();
    assert_eq!(virtual_event.conferences.len(), 1);

    // The recurring resource folded its master + RECURRENCE-ID override into one
    // recurring event whose raw iCalendar is preserved.
    let weekly = events
        .iter()
        .find(|e| e.uid.as_str() == "weekly-2002@test.local")
        .unwrap();
    assert!(weekly.is_recurring());
    assert!(weekly.recurrence_id.is_none());
    assert!(
        weekly
            .raw_ical
            .as_ref()
            .unwrap()
            .as_str()
            .contains("RECURRENCE-ID")
    );

    // ---- Occurrences: every event materializes, recurrence honored end to end. ----
    let mut total = 0;
    for key in &event_keys {
        total += store
            .index_row_counts(&event_scope, key)
            .await
            .unwrap()
            .occurrences;
    }
    let weekly_occurrences = store
        .index_row_counts(&event_scope, weekly.id.key())
        .await
        .unwrap()
        .occurrences;
    // 8 weekly instances − 1 EXDATE = 7 (the moved RECURRENCE-ID instance is still
    // one occurrence, just at its overridden time).
    assert_eq!(weekly_occurrences, 7);
    // oneoff(1) + weekly(7) + meeting(1) + virtual(1) + all-day(1) + floating(1).
    assert_eq!(total, 12);
}

#[tokio::test]
async fn mints_a_resource_href_under_the_calendar_it_is_given() {
    let provider = connect(replay(&[PRINCIPAL])).await;
    let calendar = default_calendar();
    // The conventional `<collection>/<uid>.ics`, with the UID encoded as one segment but its
    // `@` kept: the form Stalwart, SabreDAV and Nextcloud list the object under afterwards
    // (observed live), so the minted href is the id every later read reports.
    let href = provider
        .event_href(&calendar, &Uid::new("oneoff-2001@test.local").unwrap())
        .unwrap();
    assert_eq!(
        href.as_str(),
        "/dav/cal/alice%40test.local/default/oneoff-2001@test.local.ics"
    );
    // A path-unsafe UID (space, slash) is percent-encoded into one segment, so the
    // href stays a single valid resource name.
    let odd = provider
        .event_href(&calendar, &Uid::new("a b/c").unwrap())
        .unwrap();
    assert_eq!(
        odd.as_str(),
        "/dav/cal/alice%40test.local/default/a%20b%2Fc.ics"
    );
    // Another calendar of the same home, by its href; never by a bare name.
    let uid = Uid::new("x@test.local").unwrap();
    let work = CalendarId::try_from("/dav/cal/alice%40test.local/work/").unwrap();
    assert_eq!(
        provider.event_href(&work, &uid).unwrap().as_str(),
        "/dav/cal/alice%40test.local/work/x@test.local.ics"
    );
    assert!(
        provider
            .event_href(&CalendarId::try_from("work").unwrap(), &uid)
            .is_err()
    );
}

#[tokio::test]
async fn a_create_is_written_into_the_calendar_its_draft_names() {
    let replay = std::sync::Arc::new(Replay::new(vec![
        ok(PRINCIPAL),
        options(Some("1, 3, calendar-access")),
        crate::test_support::wrote(201, Some("\"e1\"")),
    ]));
    let provider = CalDavProvider::with_executor(
        Box::new(std::sync::Arc::clone(&replay)),
        "/.well-known/caldav",
        &IgnoreConnectSteps,
    )
    .await
    .expect("discovery");
    let work = CalendarId::try_from("/dav/cal/alice%40test.local/work/").unwrap();
    let stamp = "2026-06-20T00:00:00Z".parse().unwrap();
    let start =
        engine_core::time::CalendarDateTime::Floating("2026-06-22T09:00:00".parse().unwrap());
    let draft = EventDraft::new(
        work,
        Uid::new("new@test.local").unwrap(),
        "Planning",
        start.clone(),
        start,
        stamp,
    );

    // A create asking the server for a meeting of its own is refused before anything is
    // written, never stored without it: no CalDAV server makes one.
    let with_meeting = draft
        .clone()
        .conference(engine_provider::NewConference::Native(
            engine_core::calendar::ConferenceService::Teams,
        ));
    let refused = provider
        .create_event(&AccountId::try_from("a").unwrap(), &with_meeting)
        .await
        .unwrap_err();
    assert_eq!(
        refused.class(),
        engine_core::error::FailureClass::InvalidState
    );
    assert!(replay.writes().is_empty());

    let receipt = provider
        .create_event(&AccountId::try_from("a").unwrap(), &draft)
        .await
        .expect("create");

    assert_eq!(
        receipt.event.as_str(),
        "/dav/cal/alice%40test.local/work/new@test.local.ics"
    );
    assert_eq!(replay.writes()[0].href, receipt.event.as_str());
}

// The model invariant (`calendar-semantics.md`, `modeling.md`): a CalDAV event carrying
// properties absent from JSCalendar round-trips via **raw-plus-patch** without dropping
// them. We parse a resource whose body carries an `X-` property and a `VALARM` the lossy
// projection cannot express, then drive the *neutral* patch verb — a host states "retitle
// this event" and nothing else — and the wire body must still carry both, proving the
// adapter patched the stored bytes rather than re-serializing the projection.
#[tokio::test]
async fn a_patch_round_trips_raw_ical_preserving_non_jscalendar_properties() {
    use engine_core::{
        ids::{CalendarId, EventId},
        time::UtcDateTime,
        version::{ETag, RevisionTokens},
    };
    use engine_ical::parse_calendar_object;
    use engine_provider::{EventEdit, EventPatch, PatchTarget};

    use crate::test_support::wrote;

    let resource = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\n\
        UID:rt-9001@test.local\r\nDTSTART;TZID=Europe/Amsterdam:20260318T100000\r\n\
        DTEND;TZID=Europe/Amsterdam:20260318T110000\r\nSUMMARY:Round trip\r\n\
        X-CUSTOM-FLAG:keep-me\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\n\
        DESCRIPTION:Reminder\r\nEND:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let href = EventId::try_from("/dav/cal/alice%40test.local/default/rt-9001.ics").unwrap();
    let mut parsed = parse_calendar_object(
        resource,
        href.clone(),
        CalendarId::try_from("/dav/cal/alice%40test.local/default/").unwrap(),
    )
    .expect("parse");
    // The event as the store holds it: the preserved raw (which kept the X- property the
    // projection has no field for) and the revision it was read at.
    parsed.revisions = RevisionTokens::from_etag(ETag::new("\"rt-v1\""));

    // A shared executor handle, so the test can inspect the wire body after the
    // provider (which owns its executor) performs the PUT. Discovery consumes
    // PRINCIPAL and the scheduling OPTIONS, then the PUT consumes the write response.
    let exec = std::sync::Arc::new(Replay::new(vec![
        ok(PRINCIPAL),
        options(None),
        wrote(201, Some("\"rt-v2\"")),
    ]));
    let provider = CalDavProvider::with_executor(
        Box::new(exec.clone()),
        "/.well-known/caldav",
        &IgnoreConnectSteps,
    )
    .await
    .expect("discovery");
    let account = AccountId::try_from("acct").unwrap();
    let edit = EventEdit::new(
        &parsed,
        PatchTarget::Series,
        EventPatch::new(UtcDateTime::new(2026, 3, 18, 9, 0, 0).unwrap()).summary("Renamed"),
    );
    let receipt = provider
        .patch_event(&account, &parsed, &edit)
        .await
        .expect("patch");

    assert_eq!(receipt.event, href);
    assert_eq!(receipt.revisions.etag, Some(ETag::new("\"rt-v2\"")));

    // The PUT body still carries the X- property and the VALARM — nothing the projection
    // cannot express was dropped — and it is guarded by the revision the caller read.
    let writes = exec.writes();
    assert_eq!(writes[0].method, crate::transport::DavMethod::Put);
    assert_eq!(
        writes[0].precondition,
        crate::transport::Precondition::IfMatch("\"rt-v1\"".to_owned())
    );
    assert!(writes[0].body.contains("SUMMARY:Renamed"));
    assert!(writes[0].body.contains("X-CUSTOM-FLAG:keep-me"));
    assert!(writes[0].body.contains("BEGIN:VALARM"));
    assert!(writes[0].body.contains("TRIGGER:-PT15M"));
}

#[test]
fn a_redirect_is_resolved_in_href_space() {
    // Still on the connection base: a path stays a path, for the transport to resolve.
    assert_eq!(
        redirect_href("/.well-known/caldav", "/dav/cal").as_deref(),
        Some("/dav/cal")
    );
    // The hop that changes origin is absolute, so it is carried through as given.
    assert_eq!(
        redirect_href("/.well-known/caldav", "https://dav.example.net/p/").as_deref(),
        Some("https://dav.example.net/p/")
    );
    // And once absolute, a bare path belongs to *that* origin — the case that was
    // silently resolving onto the connection base, a different server.
    assert_eq!(
        redirect_href("https://dav.example.net/p/", "/dav/cal").as_deref(),
        Some("https://dav.example.net/dav/cal")
    );
}

#[test]
fn a_redirect_off_tls_is_taken_over_tls_on_its_own_host_and_refused_elsewhere() {
    // These requests carry the account's password; nothing may walk them onto http. The
    // same host is asked over TLS instead (`engine_provider::redirect_target`).
    assert_eq!(
        redirect_href("https://dav.example.net/p/", "http://dav.example.net/cal").as_deref(),
        Some("https://dav.example.net/cal")
    );
    assert_eq!(
        redirect_href("https://dav.example.net/p/", "http://cal.example.net/cal"),
        None
    );
    assert_eq!(
        redirect_href("https://dav.example.net/p/", "http://[::bad"),
        None
    );
}

#[test]
fn a_relative_href_naming_a_url_in_its_query_resolves_against_its_response() {
    assert_eq!(
        resolve_reference("https://p1.example.net/u/", "/home/?next=https://x.test/").ok(),
        Some("https://p1.example.net/home/?next=https://x.test/".to_owned())
    );
    assert_eq!(
        resolve_reference("https://p1.example.net/u/", "https://p2.example.net/h/").ok(),
        Some("https://p2.example.net/h/".to_owned())
    );
}
