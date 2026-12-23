//! A stored cursor that holds no link starts a mail folder and a calendar over. Contacts are in
//! `contact_tests`.

use engine_core::{
    ids::{AccountId, CalendarId, MailboxId},
    time::{Horizon, TimeZoneId},
};
use engine_provider::{CalendarSync, Provider};
use serde_json::json;

use super::*;
use crate::{GraphCalendarProvider, GraphProvider, cal_cursor, test_support::fake_client};

fn account() -> AccountId {
    AccountId::try_from("acct-1").unwrap()
}

fn mail(page: serde_json::Value) -> GraphProvider {
    GraphProvider::new(
        fake_client(vec![("/messages/delta?", page)]),
        MailboxId::try_from("folder-inbox").unwrap(),
    )
}

fn calendars(page: serde_json::Value) -> GraphCalendarProvider {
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
