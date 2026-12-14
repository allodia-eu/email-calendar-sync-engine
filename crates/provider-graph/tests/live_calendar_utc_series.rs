//! Gated live proof that a series the source could only read in UTC (Microsoft Graph's legacy
//! custom zone, `Event::source_zone`) is written to each CalDAV harness that is up (Stalwart,
//! SabreDAV, Nextcloud) and read back as the same instants: its weekly rule, its last date, a
//! removed occurrence and a renamed one. No Microsoft 365 account is needed: the event is the
//! one the adapter returns for such a series.

mod common;

use common::dav::{SCRATCH, remove, servers, sweep};
use engine_core::{
    calendar::{
        Event, Frequency, OverrideBuilder, Recurrence, RecurrenceBound, RecurrenceOverride,
        RecurrenceRule,
    },
    ids::{AccountId, CalendarId, EventId, Uid},
    membership::Memberships,
    sync::SyncUpdate,
    time::{CalendarDateTime, Horizon, TimeZoneId},
};
use engine_ical::serialize_event;
use engine_provider::{
    CalendarSync, NewCalendar, Provider,
    import::{EventImport, ImportedEvent},
};
use provider_caldav::{CalDavConfig, CalDavProvider, Credentials};

fn series() -> Event {
    let at = |text: &str| text.parse().unwrap();
    let mut event = Event::new(
        EventId::try_from("graph-id").unwrap(),
        Uid::new("utc-series-live@example.com").unwrap(),
        Memberships::of_one(CalendarId::try_from("cal").unwrap()),
        CalendarDateTime::Zoned {
            local: at("2020-04-25T08:00:00"),
            zone: TimeZoneId::utc(),
        },
    );
    event.title = "A series in a zone no reader could place".into();
    event.duration = "PT1H".parse().unwrap();
    event.source_zone = Some(TimeZoneId::custom("tzone://Microsoft/Custom").unwrap());
    let mut rule = RecurrenceRule::new(Frequency::Weekly);
    rule.bound = RecurrenceBound::Until(at("2020-05-30T23:59:59"));
    let mut recurrence = Recurrence::from_rule(rule);
    recurrence
        .overrides
        .insert(at("2020-05-02T08:00:00"), RecurrenceOverride::Excluded);
    recurrence.overrides.insert(
        at("2020-05-09T08:00:00"),
        OverrideBuilder::new().title("Renamed").build().unwrap(),
    );
    event.recurrence = Some(recurrence);
    event
}

#[tokio::test]
async fn live_a_series_read_in_utc_is_stored_by_every_caldav_server_on_the_same_days() {
    let servers = servers();
    if servers.is_empty() {
        eprintln!("skipping live_calendar_utc_series: no CalDAV harness address set");
        return;
    }
    let event = series();
    let written = serialize_event(&event, "2026-12-14T12:00:00Z".parse().unwrap()).unwrap();
    assert_eq!(written.left_out, ["timeZone"]);
    for server in &servers {
        let provider = CalDavProvider::connect(CalDavConfig::new(
            server.base.clone(),
            Credentials::Basic {
                username: server.user.clone(),
                password: server.pass.clone(),
            },
            engine_http::test_server::user_agent(),
        ))
        .await
        .expect("connect");
        let account = AccountId::try_from("utc-series-live").unwrap();
        sweep(server, &provider, &account).await;
        let calendar = provider
            .calendar_collections()
            .expect("CalDAV creates calendars")
            .create_calendar(&account, &NewCalendar::new(SCRATCH))
            .await
            .expect("MKCALENDAR")
            .id;
        let answers = provider
            .calendar_importer()
            .expect("an importer")
            .import_events(
                &account,
                &[EventImport::new(written.ical.clone(), calendar.clone())],
            )
            .await;
        let stored = matches!(
            answers.as_slice(),
            [Ok(ImportedEvent {
                already_there: false,
                ..
            })]
        );
        let wide = Horizon::new(
            "2020-01-01T00:00:00Z".parse().unwrap(),
            "2021-01-01T00:00:00Z".parse().unwrap(),
        )
        .unwrap();
        let read = provider
            .sync_events(&account, &calendar, None, wide)
            .await
            .expect("read the import back");
        let back: Vec<Event> = match read.update {
            SyncUpdate::Snapshot { objects, .. } => objects,
            SyncUpdate::Delta { changed, .. } => changed,
        };
        remove(server, &calendar).await;
        assert!(stored, "{}: the series was not stored", server.name);
        let [back] = back.as_slice() else {
            panic!("{}: {} events read back", server.name, back.len());
        };
        let instants: Vec<String> = engine_recurrence::expand(back, &wide, &TimeZoneId::utc())
            .unwrap()
            .into_iter()
            .map(|occurrence| occurrence.start.to_string())
            .collect();
        eprintln!("{}: occurrences {instants:?}", server.name);
        assert_eq!(back.start, event.start, "{}: the start moved", server.name);
        assert_eq!(
            instants,
            [
                "2020-04-25T08:00:00Z",
                "2020-05-09T08:00:00Z",
                "2020-05-16T08:00:00Z",
                "2020-05-23T08:00:00Z",
                "2020-05-30T08:00:00Z",
            ],
            "{}: six Saturdays less the removed one",
            server.name
        );
    }
}
