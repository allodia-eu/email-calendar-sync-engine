//! When a listing starts over: a stored cursor that holds no link, for mail and calendars (contacts
//! are in `contact_tests`), and an expired one, whose restart happens once. A link whose token
//! Graph cannot read is in `unreadable_token_tests`.

use core::time::Duration;
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
};

use engine_core::{
    error::FailureClass,
    ids::{AccountId, CalendarId, MailboxId},
    sync::SyncState,
    time::{Horizon, TimeZoneId},
};
use engine_http::test_server::{reply, scripted};
use engine_provider::{CalendarSync, ContactsProvider, Provider, ProviderError};
use engine_store::{ManualClock, Store, StoreRead, WorkerId};
use engine_sync::{IgnoreCommits, StreamTuning, sync_mail};
use serde_json::{Value, json};
use store_sqlite::SqliteStore;

use super::*;
use crate::{
    GraphCalendarProvider, GraphClient, GraphContactProvider, GraphProvider, cal_cursor,
    test_support::{
        fake_client, fake_client_fallible, folder_routes, json as parsed, retry, tls, user_agent,
    },
};

fn account() -> AccountId {
    AccountId::try_from("acct-1").unwrap()
}

fn mail(page: Value) -> GraphProvider {
    GraphProvider::new(
        fake_client(vec![("/messages/delta?", page)]),
        MailboxId::try_from("folder-inbox").unwrap(),
    )
}

fn calendars(page: Value) -> GraphCalendarProvider {
    GraphCalendarProvider::new(
        fake_client(vec![("/calendarView/delta?", page)]),
        TimeZoneId::iana("Europe/Amsterdam").unwrap(),
    )
}

fn window() -> Horizon {
    Horizon::new(
        "2026-08-01T00:00:00Z".parse().unwrap(),
        "2026-11-01T00:00:00Z".parse().unwrap(),
    )
    .unwrap()
}

#[test]
fn only_an_absolute_web_address_is_a_link() {
    for stored in [
        "https://graph.test/delta?$deltatoken=t",
        "http://[::1]:80/d",
    ] {
        assert_eq!(delta_link(stored), Some(stored));
    }
    for stored in [
        "",
        "zzzz",
        "graph-pending",
        "/me/messages/delta?$deltatoken=t",
        "https://",
        "mailto:alice@example.com",
    ] {
        assert_eq!(delta_link(stored), None, "{stored}");
    }
}

/// The cursor of a pass Graph ended without a delta link is followed by a pass that starts over,
/// not by a request for the placeholder.
#[tokio::test]
async fn a_pass_that_ended_without_a_delta_link_is_followed_by_a_snapshot() {
    let no_link = json!({ "value": [] });

    let folder = mail(no_link.clone());
    let first = folder.sync_email(&account(), None).await.unwrap();
    let next = folder
        .sync_email(&account(), Some(&first.next_cursor))
        .await
        .unwrap();
    assert!(next.is_snapshot());

    let provider = calendars(no_link);
    let calendar = CalendarId::try_from("cal-1").unwrap();
    let first = provider
        .sync_events(&account(), &calendar, None, window())
        .await
        .unwrap();
    let next = provider
        .sync_events(&account(), &calendar, Some(&first.next_cursor), window())
        .await
        .unwrap();
    assert!(next.is_snapshot());
}

#[tokio::test]
async fn a_calendar_cursor_that_holds_no_link_starts_the_calendar_over() {
    let page = json!({ "value": [], "@odata.deltaLink": "https://graph.test/fresh" });
    let calendar = CalendarId::try_from("cal-1").unwrap();
    for stored in [cal_cursor::taken("zzzz"), cal_cursor::taken("")] {
        let sync = calendars(page.clone())
            .sync_events(&account(), &calendar, Some(&stored), window())
            .await
            .unwrap();
        assert!(sync.is_snapshot());
        assert_eq!(
            sync.next_cursor,
            cal_cursor::taken("https://graph.test/fresh")
        );
    }
}

/// A client whose server answers its first two requests `410` and drops any later one, with the
/// requests it read.
fn expired_twice() -> (GraphClient, String, Arc<Mutex<Vec<String>>>) {
    let gone = include_str!("../tests/fixtures/error/sync_state_invalid.json");
    let gone = reply("410 Gone", "application/json", gone);
    let (base, seen) = scripted(vec![gone.clone(), gone]);
    let client = GraphClient::with_base("token", &base, tls(), &retry(), &user_agent()).unwrap();
    (client, format!("{base}/stored?$deltatoken=old"), seen)
}

/// The stored link was asked for, then one snapshot, and the pass ended there.
fn ended_after_one_restart(error: &ProviderError, seen: &Mutex<Vec<String>>) {
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert!(seen[0].starts_with("GET /stored?"), "{seen:?}");
    assert!(!seen[1].starts_with("GET /stored?"), "{seen:?}");
    assert_eq!(error.class(), FailureClass::NeedsResync);
    let cause = error.cause().expect("what Graph answered");
    assert_eq!(cause.to_string(), "HTTP 410 SyncStateInvalid");
}

#[tokio::test]
async fn a_mail_snapshot_answered_as_expired_ends_the_pass() {
    let (client, stored, seen) = expired_twice();
    let error = GraphProvider::new(client, MailboxId::try_from("folder-inbox").unwrap())
        .sync_email(&account(), Some(&SyncState::new(stored)))
        .await
        .unwrap_err();
    ended_after_one_restart(&error, &seen);
}

#[tokio::test]
async fn a_calendar_snapshot_answered_as_expired_ends_the_pass() {
    let (client, stored, seen) = expired_twice();
    let zone = TimeZoneId::iana("Europe/Amsterdam").unwrap();
    let calendar = CalendarId::try_from("cal-1").unwrap();
    let error = GraphCalendarProvider::new(client, zone)
        .sync_events(
            &account(),
            &calendar,
            Some(&cal_cursor::taken(&stored)),
            window(),
        )
        .await
        .unwrap_err();
    ended_after_one_restart(&error, &seen);
}

#[tokio::test]
async fn a_contact_snapshot_answered_as_expired_ends_the_pass() {
    let (client, stored, seen) = expired_twice();
    let error = GraphContactProvider::personal(client)
        .sync_contacts(&account(), Some(&SyncState::new(stored)))
        .await
        .unwrap_err();
    ended_after_one_restart(&error, &seen);
}

/// `folder`, whose listing ends in one page of `ids`, with a delta link or without.
fn listing(folder: &MailboxId, ids: &[&str], link: Option<&str>) -> GraphProvider {
    let value: Vec<Value> = ids
        .iter()
        .map(|id| json!({ "id": id, "parentFolderId": folder.as_str(), "@odata.etag": "e" }))
        .collect();
    let mut page = json!({ "value": value });
    if let Some(link) = link {
        page["@odata.deltaLink"] = json!(link);
    }
    let mut routes = vec![
        ("/messages/delta?", Ok(page)),
        ("/outlook/masterCategories", Ok(json!({ "value": [] }))),
    ];
    routes.extend(folder_routes());
    GraphProvider::new(fake_client_fallible(routes), folder.clone())
}

/// The provider keys stored for the folder `of` lists.
async fn stored(store: &SqliteStore<ManualClock>, of: &GraphProvider) -> BTreeSet<String> {
    let rows = store.scope_objects(&of.email_scope(&account())).await;
    rows.unwrap()
        .into_iter()
        .map(|(key, _)| key.as_str().to_owned())
        .collect()
}

/// Through the store: the snapshot after a placeholder removes what the folder no longer lists,
/// and nothing of the folder beside it.
#[tokio::test]
async fn the_snapshot_after_a_placeholder_removes_only_what_its_folder_no_longer_lists() {
    let keys = |ids: &[&str]| ids.iter().map(|&id| id.to_owned()).collect::<BTreeSet<_>>();
    let id_of =
        |fixture: &str| MailboxId::try_from(parsed(fixture)["id"].as_str().unwrap()).unwrap();
    let inbox = id_of(include_str!("../tests/fixtures/wellknown/inbox.json"));
    let archive = id_of(include_str!("../tests/fixtures/wellknown/archive.json"));
    let clock = ManualClock::new("2026-08-01T09:00:00Z".parse().unwrap());
    let store = SqliteStore::open_in_memory(clock).unwrap();
    let pass = async |folders: &[GraphProvider]| {
        let report = sync_mail(
            folders,
            &store,
            &account(),
            WorkerId::new("w"),
            Duration::from_mins(5),
            StreamTuning::responsive(),
            &IgnoreCommits,
        )
        .await;
        assert!(report.is_ok(), "{:?}", report.first_error());
        report
    };

    let link = "https://graph.test/messages/delta?$deltatoken=t";
    let folders = [
        listing(&inbox, &["m1", "m2"], None),
        listing(&archive, &["a1"], Some(link)),
    ];
    pass(&folders).await;
    let scope = folders[0].email_scope(&account());
    let cursor = async || store.load_sync_state(account(), &scope).await.unwrap();
    assert_eq!(cursor().await, Some(SyncState::new("graph-pending")));
    assert_eq!(stored(&store, &folders[0]).await, keys(&["m1", "m2"]));

    let folders = [
        listing(&inbox, &["m1", "m3"], Some(link)),
        listing(&archive, &[], Some(link)),
    ];
    let report = pass(&folders).await;
    assert_eq!(report.tombstoned(), 1);
    assert_eq!(stored(&store, &folders[0]).await, keys(&["m1", "m3"]));
    assert_eq!(stored(&store, &folders[1]).await, keys(&["a1"]));
    assert_eq!(cursor().await, Some(SyncState::new(link)));
}
