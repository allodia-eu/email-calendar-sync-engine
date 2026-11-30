//! Gated live check: a CalDAV event deleted and re-created between two syncs stays in the
//! store (issue #340). Skips with no `STALWART_HTTP_ADDR`.
//!
//! Stalwart reports an href that was deleted and PUT again between two syncs twice in one
//! `sync-collection` report, a `404` and then a `200`. The store applies upserts before
//! tombstones, so an adapter that passed both on would lose the live event for good: later
//! deltas never mention the href. Only a server can show that it reports the pair.
//!
//! A binary of its own because `live_caldav.rs` is at the file-length limit.

use core::time::Duration;

use engine_core::{
    calendar::Event,
    ids::{AccountId, CalendarId, Uid},
    sync::SyncUpdate,
    time::{CalendarDateTime, TimeZoneId, UtcDateTime},
};
use engine_provider::{CalendarSync, CalendarWrites, EventDeletion, EventDraft};
use engine_recurrence::Horizon;
use engine_store::{ManualClock, StoreRead, WorkerId};
use engine_sync::{IgnoreCommits, sync_calendar};
use provider_caldav::{CalDavConfig, CalDavProvider, Credentials};
use stalwart_harness::Harness;
use store_sqlite::SqliteStore;

const UID: &str = "caldav-readd-check@test.local";

fn draft(calendar: &CalendarId, uid: &Uid, title: &str) -> EventDraft {
    let at = |local: &str| CalendarDateTime::Zoned {
        local: local.parse().unwrap(),
        zone: TimeZoneId::iana("Europe/Amsterdam").unwrap(),
    };
    EventDraft::new(
        calendar.clone(),
        uid.clone(),
        title,
        at("2026-06-05T10:00:00"),
        at("2026-06-05T11:00:00"),
        UtcDateTime::new(2026, 6, 1, 12, 0, 0).unwrap(),
    )
}

async fn stored(
    store: &SqliteStore<ManualClock>,
    scope: &engine_core::sync::SyncScope,
) -> Option<Event> {
    for key in store.object_keys(scope).await.expect("object keys") {
        let payload = store
            .object_payload(scope, &key)
            .await
            .expect("object payload")
            .expect("a key the store just listed");
        let event: Event = serde_json::from_value(payload).expect("stored event");
        if event.uid.as_str() == UID {
            return Some(event);
        }
    }
    None
}

#[tokio::test]
async fn caldav_a_deleted_and_recreated_event_stays_stored() {
    let Some(harness) = Harness::from_env() else {
        eprintln!("skipping: STALWART_HTTP_ADDR unset");
        return;
    };
    harness
        .wait_until_ready(Duration::from_secs(30))
        .expect("harness ready");
    let provider = CalDavProvider::connect(CalDavConfig::new(
        format!("http://{}", harness.http_addr),
        Credentials::Basic {
            username: harness.account.clone(),
            password: harness.password.clone(),
        },
        engine_http::test_server::user_agent(),
    ))
    .await
    .expect("connect + discover");
    let account = AccountId::try_from("caldav-readd-live").unwrap();
    let SyncUpdate::Snapshot {
        objects: calendars, ..
    } = provider
        .sync_calendars(&account, None)
        .await
        .expect("list calendars")
        .sync
        .update
    else {
        panic!("a first calendar sync is a snapshot");
    };
    let calendar = calendars
        .into_iter()
        .find(|c| c.id.as_str().trim_end_matches('/').ends_with("/default"))
        .expect("the account lists its default calendar")
        .id;
    let scope = provider.event_scope(&account, &calendar);
    let uid = Uid::new(UID).unwrap();
    let href = provider.event_href(&calendar, &uid).unwrap();
    let delete = || async {
        // Unconditional: also clears the residue of an interrupted run.
        let _ = provider
            .delete_event(
                &account,
                None,
                &EventDeletion::unconditional(href.clone(), uid.clone()),
            )
            .await;
    };
    delete().await;

    let store =
        SqliteStore::open_in_memory(ManualClock::new("2026-01-01T00:00:00Z".parse().unwrap()))
            .expect("store");
    let zone = TimeZoneId::iana("Europe/Amsterdam").unwrap();
    let horizon = Horizon::new(
        "2026-01-01T00:00:00Z".parse().unwrap(),
        "2026-12-31T00:00:00Z".parse().unwrap(),
    )
    .unwrap();
    let sync = || {
        sync_calendar(
            &provider,
            &store,
            &account,
            WorkerId::new("live-readd"),
            Duration::from_mins(1),
            horizon,
            &zone,
            &IgnoreCommits,
        )
    };

    // 1-2. The event exists, and a sync stores a cursor taken while it does.
    provider
        .create_event(&account, &draft(&calendar, &uid, "Before"))
        .await
        .expect("create the event");
    sync().await.expect("sync with the event present");
    assert_eq!(stored(&store, &scope).await.unwrap().title, "Before");

    // 3. Delete it and create it again at the same href, between two syncs.
    provider
        .delete_event(
            &account,
            None,
            &EventDeletion::unconditional(href.clone(), uid.clone()),
        )
        .await
        .expect("delete the event");
    provider
        .create_event(&account, &draft(&calendar, &uid, "After"))
        .await
        .expect("create it again at the same href");

    // 4. Sync from the old cursor: the delta reports the href removed and present.
    sync()
        .await
        .expect("sync from the cursor taken before the delete");
    let after = stored(&store, &scope)
        .await
        .expect("the re-created event survives the delta that also reports its deletion");
    assert_eq!(after.title, "After");
    delete().await;
}
