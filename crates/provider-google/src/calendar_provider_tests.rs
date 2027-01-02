//! Offline calendar-provider tests: `sync_calendars` and the snapshot/delta/410-restart
//! `sync_events` drain.

use engine_core::{sync::SyncUpdate, time::Horizon};

use super::*;
use crate::test_support::{fake_client, fake_client_fallible, json};

const CALENDARS: &str = include_str!("../tests/fixtures/calendar/calendars.json");
const EVENTS: &str = include_str!("../tests/fixtures/calendar/events_list.json");
const DELTA: &str = include_str!("../tests/fixtures/calendar/events_delta.json");
const SYNC_GONE: &str = include_str!("../tests/fixtures/error/sync_token_gone.json");

fn account() -> AccountId {
    AccountId::try_from("acct-1").unwrap()
}

fn calendar() -> CalendarId {
    CalendarId::try_from("me@example.com").unwrap()
}

/// A window wide enough to be the whole calendar.
fn whole() -> Horizon {
    Horizon::new(
        "2000-01-01T00:00:00Z".parse().unwrap(),
        "2100-01-01T00:00:00Z".parse().unwrap(),
    )
    .unwrap()
}

fn provider(routes: Vec<(&'static str, serde_json::Value)>) -> GoogleCalendarProvider {
    GoogleCalendarProvider::new(fake_client(routes))
}

#[test]
fn each_calendar_has_its_own_scope_under_a_calendar_list_container() {
    let p = provider(vec![]);
    assert_eq!(
        p.event_scope(&account(), &calendar()),
        SyncScope::GoogleCalendar {
            account: account(),
            calendar: calendar()
        }
    );
    assert_eq!(
        p.calendar_scope(&account()),
        SyncScope::GoogleCalendarList { account: account() }
    );
    assert!(p.connection_info().capabilities.calendars());
}

#[tokio::test]
async fn the_calendars_schedule_as_the_primary_calendars_address() {
    let provider = provider(vec![(
        "/calendar/v3/calendars/primary",
        serde_json::json!({ "kind": "calendar#calendar", "id": "alice@example.org",
            "summary": "alice@example.org", "timeZone": "Europe/Amsterdam" }),
    )]);
    assert_eq!(
        provider.calendar_user_addresses(&account()).await.unwrap(),
        CalendarUserAddresses::Including(vec!["alice@example.org".to_owned()])
    );
}

#[tokio::test]
async fn sync_calendars_snapshots_the_list() {
    let sync = provider(vec![("/calendarList", json(CALENDARS))])
        .sync_calendars(&account(), None)
        .await
        .unwrap()
        .sync;
    assert!(sync.is_snapshot());
    let SyncUpdate::Snapshot { objects, present } = &sync.update else {
        panic!("expected a calendar snapshot");
    };
    assert_eq!(objects.len(), 2);
    assert_eq!(present.len(), 2);
}

#[tokio::test]
async fn the_default_calendar_syncs_under_its_address_not_the_alias() {
    // Its events would be keyed `primary/…` beside the same events under the address.
    let aliased = CalendarId::try_from("primary").unwrap();
    assert!(
        provider(vec![("/events?singleEvents=false", json(EVENTS))])
            .sync_events(&account(), &aliased, None, whole())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn sync_events_snapshot_reconciles_with_a_sync_token() {
    let sync = provider(vec![("/events?singleEvents=false", json(EVENTS))])
        .sync_events(&account(), &calendar(), None, whole())
        .await
        .unwrap();
    assert!(sync.is_snapshot());
    let SyncUpdate::Snapshot { objects, .. } = &sync.update else {
        panic!("expected a snapshot");
    };
    assert_eq!(objects.len(), 5);
    assert_eq!(sync.next_cursor.as_str(), "v1;events-sync-token-1");
}

#[tokio::test]
async fn sync_events_delta_is_additive_with_a_tombstone() {
    let sync = provider(vec![("syncToken=", json(DELTA))])
        .sync_events(
            &account(),
            &calendar(),
            Some(&SyncState::new("v1;events-sync-token-1")),
            whole(),
        )
        .await
        .unwrap();
    assert!(!sync.is_snapshot());
    let SyncUpdate::Delta {
        changed, removed, ..
    } = &sync.update
    else {
        panic!("expected a delta");
    };
    assert_eq!(changed.len(), 1);
    assert_eq!(removed.len(), 1);
    assert_eq!(sync.next_cursor.as_str(), "v1;events-sync-token-2");
}

#[test]
fn write_capabilities_and_debug() {
    let p = provider(vec![]);
    // Google enforces the If-Match guard → writes advertised.
    assert!(p.connection_info().capabilities.calendar_writes());
    assert!(p.connection_info().capabilities.conference_writes());
    assert!(format!("{p:?}").contains("GoogleCalendarProvider"));
}

#[tokio::test]
async fn create_patch_delete_route_through_the_provider() {
    use engine_core::{
        calendar::Event,
        ids::Uid,
        membership::Memberships,
        time::{CalendarDateTime, LocalDateTime, TimeZoneId, UtcDateTime},
        version::{ETag, RevisionTokens},
    };
    use engine_provider::{EventDeletion, EventDraft, EventEdit, EventPatch, PatchTarget};

    let stamp: UtcDateTime = "2026-07-18T10:00:00Z".parse().unwrap();
    let zoned = CalendarDateTime::Zoned {
        local: "2026-08-03T09:00:00".parse::<LocalDateTime>().unwrap(),
        zone: TimeZoneId::iana("Europe/Amsterdam").unwrap(),
    };
    let created = serde_json::json!({ "id": "srv-1", "iCalUID": "u@google.com", "etag": "\"v1\"" });
    let p = provider(vec![
        ("/events", created.clone()),
        ("/events/srv-1", created),
    ]);

    // A draft is created in the calendar it names.
    let draft = EventDraft::new(
        calendar(),
        Uid::new("u@test.local").unwrap(),
        "Meeting",
        zoned.clone(),
        zoned.clone(),
        stamp,
    );
    let receipt = p.create_event(&account(), &draft).await.unwrap();
    assert_eq!(receipt.event.key().as_str(), "me@example.com/srv-1");
    // A server that answers only under another calendar proves the request went there.
    let other = provider(vec![(
        "/calendars/other/events",
        serde_json::json!({ "id": "srv-2", "iCalUID": "o@google.com", "etag": "\"v1\"" }),
    )]);
    let elsewhere = EventDraft::new(
        CalendarId::try_from("other").unwrap(),
        Uid::new("o@test.local").unwrap(),
        "Elsewhere",
        zoned.clone(),
        zoned.clone(),
        stamp,
    );
    let receipt = other.create_event(&account(), &elsewhere).await.unwrap();
    assert_eq!(receipt.event.key().as_str(), "other/srv-2");
    assert!(
        provider(vec![(
            "/calendars/me%40example.com/events",
            serde_json::json!({})
        )])
        .create_event(&account(), &elsewhere)
        .await
        .is_err(),
        "and never to the default calendar",
    );
    // The default calendar is named by its address; the alias would be a second id for it.
    let aliased = EventDraft::new(
        CalendarId::try_from("primary").unwrap(),
        Uid::new("a@test.local").unwrap(),
        "Aliased",
        zoned.clone(),
        zoned.clone(),
        stamp,
    );
    assert!(p.create_event(&account(), &aliased).await.is_err());

    // Patch + delete route through too.
    let mut base = Event::new(
        engine_core::ids::EventId::try_from("me@example.com/srv-1").unwrap(),
        Uid::new("u@google.com").unwrap(),
        Memberships::of_one(calendar()),
        zoned,
    );
    base.revisions = RevisionTokens::from_etag(ETag::new("\"v1\""));
    let edit = EventEdit::new(
        &base,
        PatchTarget::Series,
        EventPatch::new(stamp).summary("x"),
    );
    assert!(p.patch_event(&account(), &base, &edit).await.is_ok());
    assert!(
        p.delete_event(&account(), Some(&base), &EventDeletion::of(&base))
            .await
            .is_ok()
    );

    // A delete with no stored event reaches the calendar its id names, and only that one.
    let gone = EventDeletion::unconditional(receipt.event, receipt.uid);
    let in_other = provider(vec![(
        "/calendars/other/events/srv-2",
        serde_json::Value::Null,
    )]);
    assert!(in_other.delete_event(&account(), None, &gone).await.is_ok());
    let in_default = provider(vec![(
        "/calendars/me%40example.com/events/srv-2",
        serde_json::Value::Null,
    )]);
    assert!(
        in_default
            .delete_event(&account(), None, &gone)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn sync_events_restarts_as_a_snapshot_when_the_sync_token_expired() {
    let mut routes: Vec<(&str, crate::test_support::FakeRoute)> =
        vec![("syncToken=", Err((410, json(SYNC_GONE))))];
    routes.push(("/events?singleEvents=false", Ok(json(EVENTS))));
    let sync = GoogleCalendarProvider::new(fake_client_fallible(routes))
        .sync_events(
            &account(),
            &calendar(),
            Some(&SyncState::new("v1;old")),
            whole(),
        )
        .await
        .unwrap();
    // Recovery yields a fresh snapshot, not an error.
    assert!(sync.is_snapshot());
    assert_eq!(sync.next_cursor.as_str(), "v1;events-sync-token-1");
}

/// The window the engine names bounds the snapshot: the route answers only the December range.
/// A delta carries no window at all.
#[tokio::test]
async fn sync_events_opens_over_the_window_the_engine_names() {
    let p = provider(vec![
        (
            "&timeMin=2026-12-01T00:00:00Z&timeMax=2027-01-01T00:00:00Z",
            json(EVENTS),
        ),
        ("syncToken=", json(DELTA)),
    ]);
    assert!(p.connection_info().capabilities.windowed_events());
    let december = Horizon::new(
        "2026-12-01T00:00:00Z".parse().unwrap(),
        "2026-12-31T12:00:00Z".parse().unwrap(),
    )
    .unwrap();
    let snapshot = p
        .sync_events(&account(), &calendar(), None, december)
        .await
        .unwrap();
    assert!(snapshot.is_snapshot());
    let delta = p
        .sync_events(
            &account(),
            &calendar(),
            Some(&snapshot.next_cursor),
            december,
        )
        .await
        .unwrap();
    assert!(!delta.is_snapshot());
}

/// One single event, one series and two entries that cannot be read: a single event with no time in
/// its start, and an occurrence of the series with none either.
fn with_unreadable() -> serde_json::Value {
    let at = |time: &str| serde_json::json!({ "dateTime": time, "timeZone": "Europe/Amsterdam" });
    let event = |id: &str, start: &str| {
        serde_json::json!({
            "id": id, "iCalUID": format!("{id}@example.com"), "summary": id,
            "start": at(start), "end": at("2026-12-07T10:00:00+01:00"),
        })
    };
    let nine = "2026-12-07T09:00:00+01:00";
    let mut series = event("series", nine);
    series["recurrence"] = serde_json::json!(["RRULE:FREQ=DAILY;COUNT=3"]);
    let mut moved = event("series_1", "after lunch");
    moved["recurringEventId"] = "series".into();
    moved["originalStartTime"] = at(nine);
    serde_json::json!({
        "nextSyncToken": "t1",
        "items": [event("good", nine), event("bad", "after lunch"), series, moved],
    })
}

#[tokio::test]
async fn an_event_that_cannot_be_read_is_named_and_the_others_are_read() {
    let p = provider(vec![
        ("/events?singleEvents=false", with_unreadable()),
        ("syncToken=", with_unreadable()),
    ]);
    for cursor in [None, Some(SyncState::new("v1;t0"))] {
        let sync = p
            .sync_events(&account(), &calendar(), cursor.as_ref(), whole())
            .await
            .unwrap();
        let read: Vec<&str> = sync
            .update
            .changed()
            .iter()
            .map(|e| e.id.as_str())
            .collect();
        assert_eq!(read, ["me@example.com/good"]);
        let named: Vec<&str> = sync.unreadable().iter().map(|i| i.key().as_str()).collect();
        assert_eq!(named, ["me@example.com/bad", "me@example.com/series"]);
        for item in sync.unreadable() {
            assert!(item.reason().contains("start dateTime"), "{item:?}");
            assert!(!item.reason().contains("lunch"), "{item:?}");
        }
        assert_eq!(sync.update.removed(), []);
        assert_eq!(sync.next_cursor.as_str(), "v1;t1");
    }
}

#[tokio::test]
async fn an_entry_without_a_usable_id_fails_the_pass() {
    let mut page = with_unreadable();
    page["items"][1]["id"] = serde_json::Value::Null;
    let pass = provider(vec![("/events?singleEvents=false", page)])
        .sync_events(&account(), &calendar(), None, whole())
        .await;
    assert!(pass.is_err());
}
