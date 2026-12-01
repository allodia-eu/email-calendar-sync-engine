//! Gated live proof that a Microsoft 365 calendar moves to CalDAV whole: every event read
//! through this adapter is written as iCalendar (`engine_ical::serialize_event`), imported into
//! a scratch calendar on each CalDAV harness that is up (Stalwart, SabreDAV, Nextcloud), read
//! back through the CalDAV adapter, and compared field by field
//! (`engine_ical::fidelity::differences`). An event whose `UID` another event of the source
//! already holds is linked to that one by the importer, so it is counted, not compared.
//!
//! Microsoft 365 is only read. The window is `GRAPH_EXPORT_FROM`..`GRAPH_EXPORT_UNTIL` (dates,
//! 2025-01-01..2026-01-01 by default). The account's events are real, so what this prints is
//! counts and field paths, never a value.

mod common;

use std::collections::BTreeMap;

use common::*;
use engine_core::{
    calendar::Event,
    ids::{AccountId, CalendarId},
    sync::SyncUpdate,
    time::Horizon,
};
use engine_ical::{fidelity::differences, serialize_event};
use engine_provider::{
    CalendarSync, NewCalendar, Provider,
    import::{EventImport, ImportedEvent},
};
use provider_caldav::{CalDavConfig, CalDavProvider, Credentials};

const SCRATCH: &str = "Graph export (live suite)";

struct Server {
    name: &'static str,
    base: String,
    user: String,
    pass: String,
}

fn servers() -> Vec<Server> {
    let var =
        |name: &str, default: &str| std::env::var(name).unwrap_or_else(|_| default.to_owned());
    let mut servers = Vec::new();
    for (name, gate, user, pass, user_default, pass_default) in [
        (
            "stalwart",
            "STALWART_HTTP_ADDR",
            "STALWART_ACCOUNT",
            "STALWART_PASSWORD",
            "alice@test.local",
            "harness-alice-pw",
        ),
        (
            "sabredav",
            "SABREDAV_HTTP_ADDR",
            "SABREDAV_USER",
            "SABREDAV_PASS",
            "alice@test.local",
            "sabredav-alice-pw",
        ),
        (
            "nextcloud",
            "NEXTCLOUD_HTTP_ADDR",
            "NEXTCLOUD_USER",
            "NEXTCLOUD_PASS",
            "alice",
            "nextcloud-alice-pw",
        ),
    ] {
        if let Ok(addr) = std::env::var(gate) {
            servers.push(Server {
                name,
                base: format!("http://{addr}"),
                user: var(user, user_default),
                pass: var(pass, pass_default),
            });
        }
    }
    servers
}

fn window() -> Horizon {
    let date = |name: &str, default: &str| {
        let date = std::env::var(name).unwrap_or_else(|_| default.to_owned());
        format!("{date}T00:00:00Z").parse().expect(name)
    };
    Horizon::new(
        date("GRAPH_EXPORT_FROM", "2025-01-01"),
        date("GRAPH_EXPORT_UNTIL", "2026-01-01"),
    )
    .unwrap()
}

/// A field path with the occurrence and the participant it names left out, so paths group.
fn grouped(path: &str) -> String {
    path.split('/')
        .map(|part| {
            if part.contains(':') || part.bytes().all(|b| b.is_ascii_digit()) {
                "*"
            } else {
                part
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}

#[tokio::test]
async fn live_a_microsoft_365_calendar_reads_back_from_caldav_as_it_was() {
    let Some(token) = token() else {
        eprintln!("skipping live_calendar_export: GRAPH_ACCESS_TOKEN unset");
        return;
    };
    let servers = servers();
    if servers.is_empty() {
        eprintln!("skipping live_calendar_export: no CalDAV harness address set");
        return;
    }
    let graph = graph_calendars(&token);
    let listing = graph.sync_calendars(&account(), None).await.unwrap().sync;
    let SyncUpdate::Snapshot { objects, .. } = listing.update else {
        panic!("a calendar snapshot");
    };
    let source = objects.into_iter().find(|c| c.is_default).unwrap().id;
    let read = graph
        .sync_events(&account(), &source, None, window())
        .await
        .expect("read the calendar");
    let SyncUpdate::Snapshot {
        objects: events, ..
    } = read.update
    else {
        panic!("an events snapshot");
    };
    let now = "2026-11-30T12:00:00Z".parse().unwrap();
    let mut written = Vec::new();
    let mut unwritable = 0;
    let mut left_out: BTreeMap<String, usize> = BTreeMap::new();
    for event in &events {
        match serialize_event(event, now) {
            Ok(ical) => {
                for path in &ical.left_out {
                    *left_out.entry(grouped(path)).or_default() += 1;
                }
                written.push((event, ical.ical));
            }
            Err(_) => unwritable += 1,
        }
    }
    eprintln!(
        "graph: {} events, {unwritable} not writable, left out: {left_out:?}",
        events.len()
    );
    let mut failed = Vec::new();
    for server in &servers {
        let differing = round_trip(server, &written).await;
        if differing > 0 {
            failed.push(server.name);
        }
    }
    assert_eq!(unwritable, 0);
    assert_eq!(failed, Vec::<&str>::new());
}

/// Imports `written` into a scratch calendar on `server`, reads it back and compares, answering
/// how many events differ or did not arrive.
async fn round_trip(server: &Server, written: &[(&Event, engine_core::raw::RawIcal)]) -> usize {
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
    let account = AccountId::try_from("graph-export-live").unwrap();
    sweep(server, &provider, &account).await;
    let calendar = provider
        .calendar_collections()
        .expect("CalDAV creates calendars")
        .create_calendar(&account, &NewCalendar::new(SCRATCH))
        .await
        .expect("MKCALENDAR")
        .id;
    let importer = provider.calendar_importer().expect("an importer");
    let mut refused: BTreeMap<String, usize> = BTreeMap::new();
    // A source can hold two events with one `UID`; the second is linked to the first, never
    // stored beside it, so it is counted rather than compared.
    let mut stored_here = Vec::new();
    let mut linked = 0;
    for chunk in written.chunks(50) {
        let batch: Vec<EventImport> = chunk
            .iter()
            .map(|(_, ical)| EventImport::new(ical.clone(), calendar.clone()))
            .collect();
        let answers = importer.import_events(&account, &batch).await;
        for ((event, _), answer) in chunk.iter().zip(answers) {
            match answer {
                Ok(ImportedEvent {
                    already_there: true,
                    ..
                }) => linked += 1,
                Ok(_) => stored_here.push(*event),
                Err(error) => *refused.entry(format!("{:?}", error.class())).or_default() += 1,
            }
        }
    }
    let wide = Horizon::new(
        "1900-01-01T00:00:00Z".parse().unwrap(),
        "2200-01-01T00:00:00Z".parse().unwrap(),
    )
    .unwrap();
    let read = provider
        .sync_events(&account, &calendar, None, wide)
        .await
        .expect("read the import back");
    let stored: Vec<Event> = match read.update {
        SyncUpdate::Snapshot { objects, .. } => objects,
        SyncUpdate::Delta { changed, .. } => changed,
    };
    let mut paths: BTreeMap<String, usize> = BTreeMap::new();
    let (mut missing, mut differing) = (0, 0);
    for event in stored_here {
        let Some(back) = stored.iter().find(|s| s.uid == event.uid) else {
            missing += 1;
            continue;
        };
        let found = differences(event, back);
        if !found.is_empty() {
            differing += 1;
        }
        for path in found {
            *paths.entry(grouped(&path)).or_default() += 1;
        }
    }
    remove(server, &calendar).await;
    eprintln!(
        "{}: imported {} ({linked} linked), refused {refused:?}, read back {}, missing \
         {missing}, differing {differing}: {paths:?}",
        server.name,
        written.len(),
        stored.len()
    );
    differing + missing + refused.values().sum::<usize>()
}

async fn sweep(server: &Server, provider: &CalDavProvider, account: &AccountId) {
    let listing = provider.sync_calendars(account, None).await.unwrap().sync;
    let SyncUpdate::Snapshot { objects, .. } = listing.update else {
        return;
    };
    for calendar in objects.into_iter().filter(|c| c.name == SCRATCH) {
        remove(server, &calendar.id).await;
    }
}

/// `DELETE` of the scratch calendar collection, which no engine verb does.
async fn remove(server: &Server, calendar: &CalendarId) {
    let url = format!("{}{}", server.base, calendar.as_str());
    let answer = reqwest::Client::new()
        .delete(url)
        .basic_auth(&server.user, Some(&server.pass))
        .send()
        .await
        .expect("DELETE the scratch calendar");
    assert!(answer.status().is_success(), "{}", answer.status());
}
