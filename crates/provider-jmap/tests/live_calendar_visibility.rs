//! Gated live: a calendar's `isVisible` reaches `Calendar::is_visible` (Stalwart, where
//! `Calendar/get` returns every property since v0.16.21), and stays apart from `isSubscribed`.
//!
//! The seeded `Work` calendar is hidden with a raw `Calendar/set` and put back afterwards, also
//! when a check fails. Skips with no `STALWART_HTTP_ADDR`.

mod common;

use std::panic::AssertUnwindSafe;

use common::*;
use engine_core::{calendar::Calendar, sync::SyncUpdate};
use engine_provider::CalendarSync;
use futures_util::FutureExt as _;
use serde_json::{Value, json};
use stalwart_harness::Harness;

fn call(harness: &Harness, method_calls: &Value) -> Value {
    let body = json!({
        "using": ["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:calendars"],
        "methodCalls": method_calls,
    });
    let resp = harness
        .jmap_post(body.to_string().as_bytes())
        .expect("POST /jmap/");
    serde_json::from_slice(&resp.body).expect("JSON")
}

fn set_visible(harness: &Harness, account: &str, id: &str, visible: bool) {
    let response = call(
        harness,
        &json!([["Calendar/set", {"accountId": account, "update": {id: {"isVisible": visible}}}, "s"]]),
    );
    assert!(
        response["methodResponses"][0][1]["updated"]
            .get(id)
            .is_some(),
        "{response}"
    );
}

async fn calendars(provider: &provider_jmap::JmapProvider) -> Vec<Calendar> {
    let sync = provider
        .sync_calendars(&account(), None)
        .await
        .unwrap()
        .sync;
    let SyncUpdate::Snapshot { objects, .. } = sync.update else {
        panic!("a calendar snapshot");
    };
    objects
}

#[tokio::test]
async fn live_calendar_visibility_follows_is_visible() {
    let Some(harness) = Harness::from_env() else {
        eprintln!("skipping live_calendar_visibility: STALWART_HTTP_ADDR unset");
        return;
    };
    harness
        .wait_until_ready(std::time::Duration::from_secs(30))
        .expect("ready");
    let provider = connect(&harness).await;
    let before = calendars(&provider).await;
    assert!(
        before.iter().all(|c| c.is_visible == Some(true)),
        "seeded calendars are shown"
    );
    let work = before
        .iter()
        .find(|c| c.name == "Work")
        .expect("the seeded Work calendar");
    let id = work.id.as_str().to_owned();
    let account_id =
        harness.jmap_session().unwrap()["primaryAccounts"]["urn:ietf:params:jmap:calendars"]
            .as_str()
            .unwrap()
            .to_owned();

    set_visible(&harness, &account_id, &id, false);
    let outcome = AssertUnwindSafe(async {
        let hidden = calendars(&provider).await;
        let entry = hidden.iter().find(|c| c.id.as_str() == id).unwrap();
        assert_eq!(entry.is_visible, Some(false), "hidden");
        assert_eq!(
            entry.is_subscribed, work.is_subscribed,
            "apart from isSubscribed"
        );
        assert!(
            hidden
                .iter()
                .filter(|c| c.id.as_str() != id)
                .all(|c| c.is_visible == Some(true)),
            "the others are untouched"
        );
    })
    .catch_unwind()
    .await;
    set_visible(&harness, &account_id, &id, true);
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
    assert!(
        calendars(&provider)
            .await
            .iter()
            .all(|c| c.is_visible == Some(true))
    );
}
