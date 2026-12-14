//! Offline tests for [`GraphCalendarProvider`]: scopes, capabilities, the drained
//! calendar/event syncs (fake transport + a real-HTTP replay server), and the
//! calendar-binding guard on create.

use engine_core::{ids::AccountId, sync::SyncUpdate, time::Horizon};
use engine_provider::{EventDraft, Provider, WriteGuard};

use super::*;
use crate::test_support::{fake_client, json, replay_server, retry, tls, user_agent};

const CALENDARS: &str = include_str!("../tests/fixtures/calendar/calendars.json");
const DELTA: &str = include_str!("../tests/fixtures/calendar/events_delta.json");
const MASTER: &str = include_str!("../tests/fixtures/calendar/event_master_cancellations.json");

fn account() -> AccountId {
    AccountId::try_from("acct-1").unwrap()
}

fn calendar() -> CalendarId {
    CalendarId::try_from("cal-1").unwrap()
}

/// The window the engine names: August to November 2026.
fn window() -> Horizon {
    Horizon::new(
        "2026-08-01T00:00:00Z".parse().unwrap(),
        "2026-11-01T00:00:00Z".parse().unwrap(),
    )
    .unwrap()
}

fn routes() -> Vec<(&'static str, serde_json::Value)> {
    vec![
        ("/calendars?$top", json(CALENDARS)),
        ("calendarView/delta", json(DELTA)),
        // Every pass re-reads each series master for what the delta will not report.
        ("$select=start,end,cancelledOccurrences", json(MASTER)),
    ]
}

fn provider(client: GraphClient) -> GraphCalendarProvider {
    GraphCalendarProvider::new(
        client,
        engine_core::time::TimeZoneId::iana("Europe/Amsterdam").unwrap(),
    )
}

#[tokio::test]
async fn the_calendar_schedules_as_the_mailbox_address() {
    let provider = provider(fake_client(vec![(
        "$select=displayName,mail,userPrincipalName",
        serde_json::json!({ "displayName": "Alice", "mail": "alice@contoso.example",
            "userPrincipalName": "alice@contoso.onmicrosoft.example" }),
    )]));
    assert_eq!(
        provider.calendar_user_addresses(&account()).await.unwrap(),
        CalendarUserAddresses::Including(vec!["alice@contoso.example".to_owned()])
    );
}

#[test]
fn debug_names_the_zone_without_leaking_the_token() {
    let provider = GraphCalendarProvider::new(
        GraphClient::connect("super-secret", tls(), &retry(), &user_agent()).unwrap(),
        engine_core::time::TimeZoneId::iana("Europe/Amsterdam").unwrap(),
    );
    let debug = format!("{provider:?}");
    assert!(debug.contains("Europe/Amsterdam"));
    assert!(!debug.contains("super-secret"));
}

#[test]
fn exposes_graph_calendar_scopes_and_write_capabilities() {
    let provider = provider(fake_client(vec![]));
    assert_eq!(
        provider.calendar_scope(&account()),
        SyncScope::GraphCalendarList { account: account() }
    );
    assert_eq!(
        provider.event_scope(&account(), &calendar()),
        SyncScope::GraphCalendar {
            account: account(),
            calendar: calendar(),
        }
    );
    let caps = provider.connection_info().capabilities;
    assert!(caps.calendars() && caps.calendar_writes());
    // Graph enforces the lost-update guard (If-Match), unlike JMAP.
    assert_eq!(caps.calendar_write_guard(), Some(WriteGuard::Enforced));
    assert!(caps.conference_writes());
    assert!(!caps.mail());
}

#[tokio::test]
async fn syncs_the_calendar_list_and_an_event_snapshot() {
    let provider = provider(fake_client(routes()));

    let calendars = provider
        .sync_calendars(&account(), None)
        .await
        .unwrap()
        .sync;
    let SyncUpdate::Snapshot { objects, .. } = &calendars.update else {
        panic!("expected a calendar snapshot");
    };
    assert_eq!(objects.len(), 2);
    assert_eq!(objects[0].name, "Calendar");
    assert_eq!(objects[1].name, "Extra calendar test");

    let events = provider
        .sync_events(&account(), &calendar(), None, window())
        .await
        .unwrap();
    assert!(events.is_snapshot());
    let SyncUpdate::Snapshot { objects, .. } = &events.update else {
        panic!("expected an event snapshot");
    };
    // Master + 2 singles kept; the server-expanded occurrences dropped.
    assert_eq!(objects.len(), 3);
    let series = objects
        .iter()
        .find(|e| e.is_recurring())
        .expect("the series master");
    // The exception is not an object of its own — it, and the two removals the master
    // reports, are exceptions *of* the series.
    assert_eq!(series.recurrence.as_ref().unwrap().overrides.len(), 3);
}

#[tokio::test]
async fn end_to_end_against_a_fixture_replay_server() {
    // Drive the whole stack (reqwest transport + @odata rebasing + drain) over real HTTP.
    let base = replay_server(routes());
    let client = GraphClient::with_base("t", base, tls(), &retry(), &user_agent()).unwrap();
    let provider = provider(client);
    let events = provider
        .sync_events(&account(), &calendar(), None, window())
        .await
        .unwrap();
    let SyncUpdate::Snapshot { objects, .. } = &events.update else {
        panic!("expected a snapshot");
    };
    assert_eq!(objects.len(), 3);
}

#[tokio::test]
async fn sync_events_from_a_cursor_is_a_delta() {
    use crate::test_support::fake_client_fallible;
    let cursor = crate::cal_cursor::taken("https://graph.test/me/cursor-token");
    let client = fake_client_fallible(vec![
        ("cursor-token", Ok(json(DELTA))),
        ("$select=start,end,cancelledOccurrences", Ok(json(MASTER))),
    ]);
    let events = provider(client)
        .sync_events(&account(), &calendar(), Some(&cursor), window())
        .await
        .unwrap();
    assert!(!events.is_snapshot());
    let SyncUpdate::Delta { changed, .. } = &events.update else {
        panic!("expected a delta");
    };
    assert_eq!(changed.len(), 3);
}

#[tokio::test]
async fn the_cursor_a_pass_takes_is_followed_by_the_next() {
    let first = provider(fake_client(routes()))
        .sync_events(&account(), &calendar(), None, window())
        .await
        .unwrap();
    assert!(crate::cal_cursor::link(&first.next_cursor).is_some());
    let client = crate::test_support::fake_client_fallible(vec![
        ("$deltatoken=", Ok(json(DELTA))),
        ("$select=start,end,cancelledOccurrences", Ok(json(MASTER))),
    ]);
    let next = provider(client)
        .sync_events(&account(), &calendar(), Some(&first.next_cursor), window())
        .await
        .unwrap();
    assert!(!next.is_snapshot());
}

#[tokio::test]
async fn a_cursor_an_older_reading_took_starts_the_scope_over() {
    // The link is never requested: the events it would change were stored by a reading that
    // a delta does not redo, so only a snapshot replaces them.
    let older = engine_core::sync::SyncState::new("https://graph.test/me/cursor-token");
    let events = provider(fake_client(routes()))
        .sync_events(&account(), &calendar(), Some(&older), window())
        .await
        .unwrap();
    assert!(events.is_snapshot());
}

#[tokio::test]
async fn sync_events_restarts_as_a_snapshot_when_the_deltalink_expired() {
    use crate::test_support::fake_client_fallible;
    // A stored deltaLink Graph has aged out (`410`) drops the cursor and restarts the
    // pass as a full snapshot, so the scope is never wedged.
    let cursor = crate::cal_cursor::taken("https://graph.test/me/expired-token");
    let client = fake_client_fallible(vec![
        ("expired-token", Err((410, serde_json::json!({})))),
        ("calendarView/delta", Ok(json(DELTA))),
        ("$select=start,end,cancelledOccurrences", Ok(json(MASTER))),
    ]);
    let events = provider(client)
        .sync_events(&account(), &calendar(), Some(&cursor), window())
        .await
        .unwrap();
    assert!(
        events.is_snapshot(),
        "the expired delta restarts as a snapshot"
    );
}

#[tokio::test]
async fn create_patch_delete_dispatch_to_the_writer() {
    use engine_core::{
        calendar::Event,
        ids::{EventId, Uid},
        membership::Memberships,
        time::{CalendarDateTime, LocalDateTime, TimeZoneId},
        version::{ETag, RevisionTokens},
    };
    use engine_provider::{EventDeletion, EventDraft, EventEdit, EventPatch, PatchTarget};

    use crate::test_support::fake_client_fallible;

    let zoned = |s: &str| CalendarDateTime::Zoned {
        local: s.parse::<LocalDateTime>().unwrap(),
        zone: TimeZoneId::iana("Europe/Amsterdam").unwrap(),
    };
    let stamp = "2026-07-18T10:00:00Z".parse().unwrap();
    let created =
        serde_json::json!({ "id": "new-id", "iCalUId": "new-uid", "@odata.etag": "W/\"v1\"" });
    let client = fake_client_fallible(vec![
        (
            "/events/evt-1",
            Ok(serde_json::json!({ "id": "evt-1", "iCalUId": "u", "@odata.etag": "W/\"v2\"" })),
        ),
        ("/events", Ok(created)),
    ]);
    let provider = provider(client);

    // Create in the bound calendar.
    let draft = EventDraft::new(
        calendar(),
        Uid::new("d@test.local").unwrap(),
        "probe",
        zoned("2026-09-01T09:00:00"),
        zoned("2026-09-01T09:30:00"),
        stamp,
    );
    let receipt = provider.create_event(&account(), &draft).await.unwrap();
    assert_eq!(receipt.event.as_str(), "new-id");

    // Patch + delete a synced event.
    let mut base = Event::new(
        EventId::try_from("evt-1").unwrap(),
        Uid::new("u").unwrap(),
        Memberships::of_one(calendar()),
        zoned("2026-09-01T09:00:00"),
    );
    base.revisions = RevisionTokens::from_etag(ETag::new("W/\"v1\""));
    let edit = EventEdit::new(
        &base,
        PatchTarget::Series,
        EventPatch::new(stamp).summary("x"),
    );
    assert!(provider.patch_event(&account(), &base, &edit).await.is_ok());
    assert!(
        provider
            .delete_event(&account(), None, &EventDeletion::of(&base))
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn create_refuses_a_draft_targeting_another_calendar() {
    use engine_core::time::{CalendarDateTime, LocalDateTime, TimeZoneId};
    let zoned = |s: &str| CalendarDateTime::Zoned {
        local: s.parse::<LocalDateTime>().unwrap(),
        zone: TimeZoneId::iana("Europe/Amsterdam").unwrap(),
    };
    let provider = provider(fake_client(vec![]));
    let draft = EventDraft::new(
        CalendarId::try_from("other-cal").unwrap(),
        engine_core::ids::Uid::new("u@test.local").unwrap(),
        "elsewhere",
        zoned("2026-08-03T09:00:00"),
        zoned("2026-08-03T09:30:00"),
        "2026-07-18T10:00:00Z".parse().unwrap(),
    );
    assert!(provider.create_event(&account(), &draft).await.is_err());
}

/// The window the engine names opens the `calendarView/delta`: the route answers only the
/// December range.
#[tokio::test]
async fn sync_events_opens_over_the_window_the_engine_names() {
    let client = fake_client(vec![
        (
            "startDateTime=2026-12-01T00:00:00Z&endDateTime=2027-01-01T00:00:00Z",
            json(DELTA),
        ),
        ("$select=start,end,cancelledOccurrences", json(MASTER)),
    ]);
    let provider = provider(client);
    assert!(provider.connection_info().capabilities.windowed_events());
    let december = Horizon::new(
        "2026-12-01T00:00:00Z".parse().unwrap(),
        "2026-12-31T12:00:00Z".parse().unwrap(),
    )
    .unwrap();
    let events = provider
        .sync_events(&account(), &calendar(), None, december)
        .await
        .unwrap();
    assert!(events.is_snapshot());
}

/// Graph opens a cursor over at most a hundred years and answers a wider window with a `500`,
/// so the widest one opens and the next day is refused before anything is sent.
#[tokio::test]
async fn a_window_over_a_hundred_years_is_refused_before_it_is_sent() {
    let widest = "startDateTime=1951-03-01T00:00:00Z&endDateTime=2051-03-01T00:00:00Z";
    let client = fake_client(vec![
        (widest, json(DELTA)),
        ("$select=start,end,cancelledOccurrences", json(MASTER)),
    ]);
    let provider = provider(client);
    let days = |from: &str, until: &str| {
        Horizon::new(
            format!("{from}T00:00:00Z").parse().unwrap(),
            format!("{until}T00:00:00Z").parse().unwrap(),
        )
        .unwrap()
    };
    provider
        .sync_events(
            &account(),
            &calendar(),
            None,
            days("1951-03-01", "2051-03-01"),
        )
        .await
        .expect("a hundred years opens");
    let refused = provider
        .sync_events(
            &account(),
            &calendar(),
            None,
            days("1951-03-01", "2051-03-02"),
        )
        .await
        .unwrap_err();
    assert!(!refused.is_retryable(), "{refused:?}");
}

#[tokio::test]
async fn a_cursor_is_followed_whatever_window_the_host_names_now() {
    use crate::test_support::fake_client_fallible;
    let cursor = crate::cal_cursor::taken("https://graph.test/me/cursor-token");
    let client = fake_client_fallible(vec![
        ("cursor-token", Ok(json(DELTA))),
        ("$select=start,end,cancelledOccurrences", Ok(json(MASTER))),
    ]);
    let wide = Horizon::new(
        "1900-01-01T00:00:00Z".parse().unwrap(),
        "2200-01-01T00:00:00Z".parse().unwrap(),
    )
    .unwrap();
    provider(client)
        .sync_events(&account(), &calendar(), Some(&cursor), wide)
        .await
        .expect("the cursor's link carries its own window");
}

#[tokio::test]
async fn a_window_from_a_leap_day_ends_on_the_28th_a_century_on() {
    let client = fake_client(vec![
        ("calendarView/delta", json(DELTA)),
        ("$select=start,end,cancelledOccurrences", json(MASTER)),
    ]);
    let provider = provider(client);
    let from_leap_day = |until: &str| {
        Horizon::new(
            "2000-02-29T00:00:00Z".parse().unwrap(),
            format!("{until}T00:00:00Z").parse().unwrap(),
        )
        .unwrap()
    };
    provider
        .sync_events(&account(), &calendar(), None, from_leap_day("2100-02-28"))
        .await
        .expect("28 February 2100 is a hundred years on");
    let refused = provider
        .sync_events(&account(), &calendar(), None, from_leap_day("2100-03-01"))
        .await
        .unwrap_err();
    assert!(!refused.is_retryable(), "{refused:?}");
}
