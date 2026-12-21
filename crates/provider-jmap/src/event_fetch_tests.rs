//! `JmapProvider::fetch_events` against `BoundedServer`, which refuses a `Foo/get` of more ids
//! than its `maxObjectsInGet` and logs every request it is sent.

use std::sync::Arc;

use engine_core::{error::FailureClass, ids::EventId};
use serde_json::{Value, json};

use crate::{
    JmapProvider,
    provider::bounded_server::{BoundedServer, event},
};

fn server_of(limit: usize, events: impl IntoIterator<Item = Value>) -> Arc<BoundedServer> {
    let server = Arc::new(BoundedServer::new(limit));
    server.seed("CalendarEvent", events);
    server
}

fn provider_over(server: &Arc<BoundedServer>) -> JmapProvider {
    JmapProvider::with_executor(Box::new(server.clone()))
}

fn ids(names: &[&str]) -> Vec<EventId> {
    names
        .iter()
        .map(|n| EventId::try_from(*n).unwrap())
        .collect()
}

/// Every `CalendarEvent/get` the server was sent, by its arguments.
fn gets(server: &BoundedServer) -> Vec<Value> {
    server
        .requests
        .lock()
        .unwrap()
        .iter()
        .flat_map(|request| request["methodCalls"].as_array().unwrap().clone())
        .filter(|call| call[0] == "CalendarEvent/get")
        .map(|call| call[1].clone())
        .collect()
}

/// A weekly series whose first occurrence is long before any span a host would show.
fn series() -> Value {
    json!({
        "id": "s1",
        "@type": "Event",
        "uid": "series-1@example.com",
        "calendarIds": { "cal": true },
        "title": "Stand-up",
        "start": "2025-01-06T09:30:00",
        "timeZone": "Europe/Amsterdam",
        "duration": "PT15M",
        "recurrenceRules": [{ "@type": "RecurrenceRule", "frequency": "weekly" }],
        "recurrenceOverrides": { "2025-01-13T09:30:00": { "title": "Stand-up, moved" } }
    })
}

#[tokio::test]
async fn reads_each_event_whole_by_its_id() {
    let server = server_of(50, [event(1), series()]);
    let events = provider_over(&server)
        .fetch_events(&ids(&["s1", "e00001"]))
        .await
        .unwrap();
    let mut titles: Vec<&str> = events.iter().map(|e| e.title.as_str()).collect();
    titles.sort_unstable();
    assert_eq!(titles, ["Event 1", "Stand-up"]);
    let stand_up = events.iter().find(|e| e.id.as_str() == "s1").unwrap();
    let recurrence = stand_up
        .recurrence
        .as_ref()
        .expect("the series' rules are read");
    assert_eq!(recurrence.rules.len(), 1);
    assert_eq!(recurrence.overrides.len(), 1);
    let sent = gets(&server);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["ids"], json!(["s1", "e00001"]));
    assert!(
        sent[0].get("properties").is_none(),
        "every property is asked for: {}",
        sent[0]
    );
}

#[tokio::test]
async fn an_id_the_account_no_longer_has_is_absent() {
    let server = server_of(50, [event(1)]);
    let events = provider_over(&server)
        .fetch_events(&ids(&["e00001", "gone"]))
        .await
        .unwrap();
    let read: Vec<&str> = events.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(read, ["e00001"]);
}

#[tokio::test]
async fn asks_no_more_ids_at_a_time_than_the_server_takes() {
    let server = server_of(2, (1..=5).map(event));
    let names: Vec<String> = (1..=5).map(|n| format!("e{n:05}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let events = provider_over(&server)
        .fetch_events(&ids(&names))
        .await
        .unwrap();
    assert_eq!(events.len(), 5);
    let sizes: Vec<usize> = gets(&server)
        .iter()
        .map(|get| get["ids"].as_array().unwrap().len())
        .collect();
    assert_eq!(sizes, [2, 2, 1]);
}

#[tokio::test]
async fn an_id_named_twice_is_asked_and_read_once() {
    let server = server_of(2, (1..=3).map(event));
    let events = provider_over(&server)
        .fetch_events(&ids(&["e00001", "e00002", "e00001", "e00003", "e00002"]))
        .await
        .unwrap();
    let mut read: Vec<&str> = events.iter().map(|e| e.id.as_str()).collect();
    read.sort_unstable();
    assert_eq!(read, ["e00001", "e00002", "e00003"]);
    let asked: Vec<Value> = gets(&server).iter().map(|get| get["ids"].clone()).collect();
    assert_eq!(asked, [json!(["e00001", "e00002"]), json!(["e00003"])]);
}

#[tokio::test]
async fn no_ids_sends_nothing() {
    let server = server_of(50, [event(1)]);
    let events = provider_over(&server).fetch_events(&[]).await.unwrap();
    assert_eq!(events, []);
    assert_eq!(server.request_count(), 0);
}

#[tokio::test]
async fn an_event_that_cannot_be_read_fails_the_fetch() {
    let mut broken = event(1);
    broken["calendarIds"] = json!({});
    let server = server_of(50, [broken]);
    let error = provider_over(&server)
        .fetch_events(&ids(&["e00001"]))
        .await
        .unwrap_err();
    assert_eq!(error.class(), FailureClass::Permanent);
}
