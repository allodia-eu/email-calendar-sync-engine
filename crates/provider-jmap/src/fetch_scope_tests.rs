//! A whole-scope sync stays inside the server's `maxObjectsInGet`, however large the scope.
//!
//! Driven by [`BoundedServer`], which refuses an oversized `/get` the way a real server does,
//! so each test fails on code that asks for more than one request may carry.

use std::{collections::BTreeSet, sync::Arc};

use engine_core::sync::{SyncState, SyncUpdate};
use engine_provider::{CalendarSync, ContactSourceSync, ContactsProvider, Provider};

use super::{
    JmapProvider,
    bounded_server::{BoundedServer, card, event, mailbox},
    provider_test_support::{FakeExecutor, account},
};

const LIMIT: usize = 500;

fn provider_over(server: &Arc<BoundedServer>) -> JmapProvider {
    JmapProvider::with_executor(Box::new(server.clone()))
}

fn keys<T: engine_core::sync::Keyed>(objects: &[T]) -> BTreeSet<String> {
    objects
        .iter()
        .map(|object| object.provider_key().as_str().to_owned())
        .collect()
}

#[tokio::test]
async fn an_event_snapshot_larger_than_one_get_arrives_whole() {
    let server = Arc::new(BoundedServer::new(LIMIT));
    server.seed("CalendarEvent", (0..1203).map(event));

    let sync = provider_over(&server)
        .sync_events(&account(), &any_calendar(), None, whole())
        .await
        .unwrap();

    let SyncUpdate::Snapshot { objects, present } = &sync.update else {
        panic!("a complete pass is a snapshot");
    };
    assert_eq!(objects.len(), 1203);
    assert_eq!(present.len(), 1203);
    assert_eq!(sync.next_cursor.as_str(), server.state("CalendarEvent"));
    assert_eq!(
        server.request_count(),
        4,
        "three pages of at most {LIMIT}, and a listing"
    );
}

#[tokio::test]
async fn a_server_that_caps_its_query_is_paged_to_the_end() {
    let server = Arc::new(BoundedServer::new(LIMIT).with_query_cap(100));
    server.seed("CalendarEvent", (0..250).map(event));

    let sync = provider_over(&server)
        .sync_events(&account(), &any_calendar(), None, whole())
        .await
        .unwrap();

    let SyncUpdate::Snapshot { objects, .. } = &sync.update else {
        panic!("a complete pass is a snapshot");
    };
    assert_eq!(objects.len(), 250);
}

/// A destroy on a page already read moves the query, so the server-ordered walk lists the ids
/// again; it missed nothing, and the destroyed event leaves with the next delta.
#[tokio::test]
async fn a_destroy_during_the_walk_is_checked_against_a_fresh_listing() {
    let server = Arc::new(BoundedServer::new(LIMIT));
    server.seed("CalendarEvent", (0..1203).map(event));
    let before = server.state("CalendarEvent");
    server.change_after(0, "CalendarEvent", |store| store.destroy("e00000"));
    let provider = provider_over(&server);

    let sync = provider
        .sync_events(&account(), &any_calendar(), None, whole())
        .await
        .unwrap();

    let SyncUpdate::Snapshot { objects, present } = &sync.update else {
        panic!("a first sync is a snapshot");
    };
    assert_eq!(objects.len(), 1203);
    assert_eq!(present.len(), 1203);
    assert!(
        keys(objects).contains("e00500"),
        "the id that opened page two"
    );
    assert_eq!(sync.next_cursor.as_str(), before);
    assert_eq!(server.request_count(), 4, "the walk, then a listing of ids");

    let delta = provider
        .sync_events(
            &account(),
            &any_calendar(),
            Some(&sync.next_cursor),
            whole(),
        )
        .await
        .unwrap();
    let SyncUpdate::Delta { removed, .. } = &delta.update else {
        panic!("a cursor gives a delta");
    };
    assert_eq!(removed.len(), 1);
}

#[tokio::test]
async fn a_mailbox_tree_larger_than_one_get_arrives_whole() {
    let server = Arc::new(BoundedServer::new(LIMIT));
    server.seed("Mailbox", (0..1203).map(mailbox));

    let sync = provider_over(&server)
        .sync_mailboxes(&account(), None)
        .await
        .unwrap();

    let SyncUpdate::Snapshot { objects, present } = &sync.update else {
        panic!("a complete pass is a snapshot");
    };
    assert_eq!(objects.len(), 1203);
    assert_eq!(present.len(), 1203);
    assert_eq!(
        server.request_count(),
        4,
        "three pages of at most {LIMIT}, and a listing"
    );
}

#[tokio::test]
async fn an_event_delta_larger_than_one_get_arrives_whole() {
    let server = Arc::new(BoundedServer::new(LIMIT));
    server.seed("CalendarEvent", (0..10).map(event));
    let since = SyncState::new(server.state("CalendarEvent"));
    server.change("CalendarEvent", |store| {
        (10..1210).for_each(|n| store.upsert(event(n)));
        store.destroy("e00003");
    });

    let sync = provider_over(&server)
        .sync_events(&account(), &any_calendar(), Some(&since), whole())
        .await
        .unwrap();

    let SyncUpdate::Delta {
        changed, removed, ..
    } = &sync.update
    else {
        panic!("a cursor gives a delta");
    };
    assert_eq!(changed.len(), 1200);
    assert_eq!(removed.len(), 1);
    assert_eq!(sync.next_cursor.as_str(), server.state("CalendarEvent"));
}

/// Paged changes are applied in order: an object created on one page and destroyed on a later
/// one is gone, and one destroyed and then created again is present.
#[tokio::test]
async fn a_paged_delta_keeps_the_last_word_on_each_object() {
    let server = Arc::new(BoundedServer::new(LIMIT));
    server.seed("CalendarEvent", (0..2).map(event));
    let since = SyncState::new(server.state("CalendarEvent"));
    server.change("CalendarEvent", |store| {
        store.upsert(event(5000));
        store.destroy("e00001");
        (10..610).for_each(|n| store.upsert(event(n)));
        store.destroy("e05000");
        store.upsert(event(1));
    });

    let sync = provider_over(&server)
        .sync_events(&account(), &any_calendar(), Some(&since), whole())
        .await
        .unwrap();

    let SyncUpdate::Delta {
        changed, removed, ..
    } = &sync.update
    else {
        panic!("a cursor gives a delta");
    };
    let changed = keys(changed);
    let removed: BTreeSet<_> = removed.iter().map(|key| key.as_str().to_owned()).collect();
    assert!(!changed.contains("e05000") && removed.contains("e05000"));
    assert!(changed.contains("e00001") && !removed.contains("e00001"));
    assert_eq!(changed.len(), 601);
}

#[tokio::test]
async fn a_contact_snapshot_larger_than_one_get_arrives_whole() {
    let server = Arc::new(BoundedServer::new(LIMIT));
    server.seed("ContactCard", (0..1203).map(card));

    let ContactSourceSync::Available { sync, .. } = provider_over(&server)
        .sync_contacts(&account(), None)
        .await
        .unwrap()
    else {
        panic!("the server has contacts");
    };

    let SyncUpdate::Snapshot { objects, present } = &sync.update else {
        panic!("a complete pass is a snapshot");
    };
    assert_eq!((objects.len(), present.len()), (1203, 1203));
}

#[tokio::test]
async fn a_contact_delta_larger_than_one_get_arrives_whole() {
    let server = Arc::new(BoundedServer::new(LIMIT));
    let since = SyncState::new(server.state("ContactCard"));
    server.change("ContactCard", |store| {
        (0..1203).for_each(|n| store.upsert(card(n)));
    });

    let ContactSourceSync::Available { sync, .. } = provider_over(&server)
        .sync_contacts(&account(), Some(&since))
        .await
        .unwrap()
    else {
        panic!("the server has contacts");
    };

    let SyncUpdate::Delta { changed, .. } = &sync.update else {
        panic!("a cursor gives a delta");
    };
    assert_eq!(changed.len(), 1203);
}

#[tokio::test]
async fn a_container_delta_larger_than_one_get_arrives_whole() {
    let server = Arc::new(BoundedServer::new(LIMIT));
    let since = SyncState::new(server.state("Calendar"));
    server.change("Calendar", |store| {
        (0..1203).for_each(|n| {
            store
                .upsert(serde_json::json!({ "id": format!("cal{n:05}"), "name": format!("C{n}") }));
        });
    });

    let sync = provider_over(&server)
        .sync_calendars(&account(), Some(&since))
        .await
        .unwrap()
        .sync;

    let SyncUpdate::Delta { changed, .. } = &sync.update else {
        panic!("a cursor gives a delta");
    };
    assert_eq!(changed.len(), 1203);
    assert_eq!(sync.next_cursor.as_str(), server.state("Calendar"));
}

/// A server that keeps saying there is more without moving its state would page forever, so the
/// pass recovers with a snapshot as it would from `cannotCalculateChanges`.
#[tokio::test]
async fn more_changes_without_a_new_state_recovers_with_a_snapshot() {
    let stuck = serde_json::json!({ "methodResponses": [
        ["CalendarEvent/changes", { "accountId": "c", "oldState": "s1", "newState": "s1",
            "hasMoreChanges": true, "created": [], "updated": [], "destroyed": [] }, "0"],
        ["CalendarEvent/get", { "accountId": "c", "state": "s1", "list": [] }, "1"],
        ["CalendarEvent/get", { "accountId": "c", "state": "s1", "list": [] }, "2"]
    ] });
    let snapshot = serde_json::json!({ "methodResponses": [
        ["CalendarEvent/query", { "accountId": "c", "queryState": "q1", "ids": [],
            "position": 0, "total": 0, "canCalculateChanges": false }, "0"],
        ["CalendarEvent/get", { "accountId": "c", "state": "s2", "list": [] }, "1"]
    ] });
    let (provider, exec) = super::provider_test_support::recording(vec![stuck, snapshot]);

    let sync = provider
        .sync_events(
            &account(),
            &any_calendar(),
            Some(&SyncState::new("s1")),
            whole(),
        )
        .await
        .unwrap();

    assert!(sync.update.is_snapshot(), "{:?}", sync.update);
    assert_eq!(sync.next_cursor.as_str(), "s2");
    assert_eq!(exec.request_count(), 2);
}

/// Events and contacts are read whole, not streamed, so a delta that gets stuck past its first
/// page delivers nothing of it: the pass recovers with a snapshot, and no pass ends short.
#[tokio::test]
async fn a_delta_stuck_past_its_first_page_recovers_with_a_snapshot_not_a_short_pass() {
    let first = serde_json::json!({ "methodResponses": [
        ["CalendarEvent/changes", { "accountId": "c", "oldState": "s1", "newState": "s2",
            "hasMoreChanges": true, "created": [], "updated": [], "destroyed": [] }, "0"],
        ["CalendarEvent/get", { "accountId": "c", "state": "s2", "list": [] }, "1"],
        ["CalendarEvent/get", { "accountId": "c", "state": "s2", "list": [] }, "2"]
    ] });
    let stuck = serde_json::json!({
        "methodResponses": [["error", { "type": "cannotCalculateChanges" }, "0"]]
    });
    let snapshot = serde_json::json!({ "methodResponses": [
        ["CalendarEvent/query", { "accountId": "c", "queryState": "q1", "ids": [],
            "position": 0, "total": 0, "canCalculateChanges": false }, "0"],
        ["CalendarEvent/get", { "accountId": "c", "state": "s3", "list": [] }, "1"]
    ] });
    let (provider, _) = super::provider_test_support::recording(vec![first, stuck, snapshot]);

    let sync = provider
        .sync_events(
            &account(),
            &any_calendar(),
            Some(&SyncState::new("s1")),
            whole(),
        )
        .await
        .unwrap();

    assert!(sync.update.is_snapshot(), "{:?}", sync.update);
    assert_eq!(sync.next_cursor.as_str(), "s3");
}

/// The same for contacts: the first page's changes are not delivered, the snapshot is.
#[tokio::test]
async fn a_contact_delta_stuck_past_its_first_page_recovers_with_a_snapshot() {
    let first = serde_json::json!({ "methodResponses": [
        ["ContactCard/changes", { "accountId": "c", "oldState": "s1", "newState": "s2",
            "hasMoreChanges": true, "created": [], "updated": [], "destroyed": [] }, "0"],
        ["ContactCard/get", { "accountId": "c", "state": "s2", "list": [] }, "1"],
        ["ContactCard/get", { "accountId": "c", "state": "s2", "list": [] }, "2"]
    ] });
    let stuck = serde_json::json!({
        "methodResponses": [["error", { "type": "cannotCalculateChanges" }, "0"]]
    });
    let snapshot = serde_json::json!({ "methodResponses": [
        ["ContactCard/query", { "accountId": "c", "queryState": "q1", "ids": [],
            "position": 0, "total": 0, "canCalculateChanges": false }, "0"],
        ["ContactCard/get", { "accountId": "c", "state": "s3", "list": [] }, "1"]
    ] });
    let (provider, _) = super::provider_test_support::recording(vec![first, stuck, snapshot]);

    let ContactSourceSync::Available {
        sync,
        cursor_recovered,
    } = provider
        .sync_contacts(&account(), Some(&SyncState::new("s1")))
        .await
        .unwrap()
    else {
        panic!("contacts are available");
    };

    assert!(
        cursor_recovered && sync.update.is_snapshot(),
        "{:?}",
        sync.update
    );
    assert_eq!(sync.next_cursor.as_str(), "s3");
}

/// JMAP's event state is account-wide, so which calendar asks for it does not matter.
fn any_calendar() -> engine_core::ids::CalendarId {
    engine_core::ids::CalendarId::try_from("any").unwrap()
}

/// The window an event fetch names: JMAP reads the account whole and ignores it.
fn whole() -> engine_core::time::Horizon {
    engine_core::time::Horizon::new(
        "2000-01-01T00:00:00Z".parse().unwrap(),
        "2100-01-01T00:00:00Z".parse().unwrap(),
    )
    .unwrap()
}

/// `Mailbox/get` carries the server's `totalEmails` only when it is not told which properties
/// to return, so the request must name none. A property list added later for the badge's sake
/// would silently drop the total, and the canned response would still parse.
#[tokio::test]
async fn mailbox_sync_asks_for_every_property() {
    let response = serde_json::json!({ "methodResponses": [
        ["Mailbox/query", { "queryState": "q1", "position": 0, "total": 1, "ids": ["m1"] }, "0"],
        ["Mailbox/get", {
            "accountId": "c", "state": "s1", "notFound": [],
            "list": [{ "id": "m1", "name": "Inbox", "role": "inbox",
                       "totalEmails": 1200, "unreadEmails": 545 }]
        }, "1"]
    ] });
    let exec = Arc::new(FakeExecutor::new(vec![response]));
    let provider = JmapProvider::with_executor(Box::new(exec.clone()));

    let sync = provider.sync_mailboxes(&account(), None).await.unwrap();

    let request = exec.requests.lock().unwrap()[0].clone();
    let get = request["methodCalls"]
        .as_array()
        .unwrap()
        .iter()
        .find(|call| call[0] == "Mailbox/get")
        .unwrap_or_else(|| panic!("no Mailbox/get in {request}"));
    assert!(get[1].get("properties").is_none(), "{request}");
    let SyncUpdate::Snapshot { objects, .. } = &sync.update else {
        panic!("a first pass is a snapshot");
    };
    assert_eq!(objects[0].total_count, Some(1200));
    assert_eq!(objects[0].unread_count, Some(545));
}

/// An event whose start is no time is named beside the others, in a snapshot and in a delta.
#[tokio::test]
async fn an_event_that_cannot_be_read_is_named_and_the_others_are_read() {
    let bad = |n| {
        let mut event = event(n);
        event["start"] = "after lunch".into();
        event
    };
    let server = Arc::new(BoundedServer::new(LIMIT));
    server.seed("CalendarEvent", [event(0), bad(1), event(2)]);
    let provider = provider_over(&server);

    let sync = provider
        .sync_events(&account(), &any_calendar(), None, whole())
        .await
        .unwrap();
    let SyncUpdate::Snapshot { objects, present } = &sync.update else {
        panic!("a first sync is a snapshot");
    };
    assert_eq!(
        keys(objects),
        BTreeSet::from(["e00000".into(), "e00002".into()])
    );
    assert_eq!(present.len(), 3);
    let [item] = sync.unreadable() else {
        panic!("one event is named: {:?}", sync.unreadable());
    };
    assert_eq!(item.key().as_str(), "e00001");
    assert!(item.reason().contains("start") && !item.reason().contains("lunch"));

    server.change("CalendarEvent", |store| {
        store.upsert(event(1));
        store.upsert(bad(2));
        store.destroy("e00000");
    });
    let delta = provider
        .sync_events(
            &account(),
            &any_calendar(),
            Some(&sync.next_cursor),
            whole(),
        )
        .await
        .unwrap();
    assert_eq!(
        keys(delta.update.changed()),
        BTreeSet::from(["e00001".into()])
    );
    assert_eq!(delta.update.removed().len(), 1);
    assert_eq!(delta.unreadable()[0].key().as_str(), "e00002");
    assert_eq!(delta.next_cursor.as_str(), server.state("CalendarEvent"));
}

#[test]
fn an_event_without_a_usable_id_fails_the_pass() {
    let nameless = serde_json::json!({ "uid": "u1", "start": "after lunch" });
    assert!(crate::readable::readable_event(&nameless).is_err());
}
