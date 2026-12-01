//! Gated live proof that `Calendar::is_visible` follows `calendarList`'s `selected` and `hidden`
//! on the throwaway account (`GOOGLE_ACCESS_TOKEN`).
//!
//! The subscribed holiday calendar is unchecked (`selected: false`) and then hidden
//! (`hidden: true`), and read back each time; its entry is put back as found, also when a check
//! fails. Hidden calendars are not listed unless `showHidden=true`, which the adapter does not
//! ask, so a hidden calendar must be absent rather than listed as not visible.

mod common;

use std::panic::AssertUnwindSafe;

use common::*;
use engine_core::{calendar::Calendar, sync::SyncUpdate};
use engine_provider::CalendarSync;
use futures_util::FutureExt as _;
use reqwest::Method;
use serde_json::{Value, json};

const API: &str = "https://www.googleapis.com/calendar/v3";

async fn patch_entry(token: &str, id: &str, body: Value) -> u16 {
    let http = engine_tls::TlsClientConfig::bundled()
        .reqwest_builder()
        .build()
        .expect("an HTTP client on the engine's TLS policy");
    let url = format!("{API}/users/me/calendarList/{}", id.replace('#', "%23"));
    http.request(Method::PATCH, url)
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .expect("a response")
        .status()
        .as_u16()
}

async fn listed(token: &str) -> Vec<Calendar> {
    let sync = calendar_provider(token.to_owned())
        .sync_calendars(&account(), None)
        .await
        .expect("sync calendars")
        .sync;
    let SyncUpdate::Snapshot { objects, .. } = sync.update else {
        panic!("expected a calendar snapshot");
    };
    objects
}

#[tokio::test]
async fn live_calendar_visibility_follows_selected_and_hidden() {
    let Some(token) = token() else {
        eprintln!("skipping live_calendar_visibility: GOOGLE_ACCESS_TOKEN unset");
        return;
    };
    let before = listed(&token).await;
    let primary = before.iter().find(|c| c.is_default).expect("a primary");
    assert_eq!(
        primary.is_visible,
        Some(true),
        "the primary calendar is selected"
    );
    let holiday = before
        .iter()
        .find(|c| !c.is_default && c.id.as_str().contains("#holiday"))
        .expect("the subscribed holiday calendar");
    let id = holiday.id.as_str().to_owned();
    assert_eq!(
        holiday.is_visible,
        Some(true),
        "it is checked in the list as found"
    );

    let outcome = AssertUnwindSafe(async {
        assert_eq!(
            patch_entry(&token, &id, json!({"selected": false})).await,
            200
        );
        let unchecked = listed(&token).await;
        let entry = unchecked
            .iter()
            .find(|c| c.id.as_str() == id)
            .expect("listed");
        assert_eq!(entry.is_visible, Some(false), "unchecked in the list");
        assert!(entry.is_subscribed, "still on the list");

        assert_eq!(
            patch_entry(&token, &id, json!({"selected": true, "hidden": true})).await,
            200
        );
        assert!(
            listed(&token).await.iter().all(|c| c.id.as_str() != id),
            "a hidden calendar is not listed without showHidden"
        );
    })
    .catch_unwind()
    .await;
    let restored = patch_entry(&token, &id, json!({"selected": true, "hidden": false})).await;
    assert_eq!(restored, 200, "the entry is put back");
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
    let after = listed(&token).await;
    assert_eq!(
        after
            .iter()
            .find(|c| c.id.as_str() == id)
            .unwrap()
            .is_visible,
        Some(true)
    );
}
