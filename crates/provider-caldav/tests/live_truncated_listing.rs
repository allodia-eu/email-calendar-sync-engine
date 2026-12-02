//! Gated live check: a collection larger than a server's listing limit is read whole, and so is
//! the change set a held token returns (RFC 6578 §3.6). Skips per server with no
//! `STALWART_HTTP_ADDR`, `SABREDAV_HTTP_ADDR` or `NEXTCLOUD_HTTP_ADDR`.
//!
//! Stalwart stops a `sync-collection` answer at 2,000 resources with a `507` for the collection
//! and the token to go on with (`docs/spec-deviations.md`, "Permitted, and easy to get wrong"). A
//! reader that took the first answer for the collection would call everything past it deleted. Each
//! test seeds a calendar of its own with more events than that, reads it, adds as many again, reads
//! the change set, and deletes the calendar. The two other servers are run through the same steps
//! to record whether they truncate at all.

use core::time::Duration;

use engine_core::{
    ids::{AccountId, CalendarId},
    sync::SyncUpdate,
    time::Horizon,
};
use engine_provider::{CalendarCollections, CalendarSync, NewCalendar};
use futures_util::FutureExt;
use provider_caldav::{CalDavConfig, CalDavProvider, Credentials};
use stalwart_harness::Harness;

/// The window an event fetch names; this transport reads a calendar whole and ignores it.
fn whole() -> Horizon {
    Horizon::new(
        "2000-01-01T00:00:00Z".parse().unwrap(),
        "2100-01-01T00:00:00Z".parse().unwrap(),
    )
    .unwrap()
}

/// More than the 2,000 a Stalwart answer holds.
const EVENTS: usize = 2_100;
/// The change set after a held token: as large as the limit on a server that truncates, and
/// smaller on one that is slow to fill (Nextcloud) and does not.
const SLOW_DELTA: usize = 200;
const SEEDERS: usize = 3;

fn event(round: &str, n: usize) -> (String, String) {
    let name = format!("truncated-{round}-{n:05}");
    let ical = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Example//EN\r\nBEGIN:VEVENT\r\nUID:{name}@test.local\r\nDTSTAMP:20260101T000000Z\r\nDTSTART:20260318T100000Z\r\nDTEND:20260318T110000Z\r\nSUMMARY:Event {n}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    );
    (format!("{name}.ics"), ical)
}

/// `PUT`s `EVENTS` events into `collection` (an absolute URL), a few at a time. A server that
/// limits concurrent requests answers `400`; that one is tried again.
async fn seed(
    http: &reqwest::Client,
    collection: &str,
    user: &str,
    pass: &str,
    round: &'static str,
    count: usize,
) {
    let mut tasks = tokio::task::JoinSet::new();
    for lane in 0..SEEDERS {
        let (http, collection, user, pass) = (
            http.clone(),
            collection.to_owned(),
            user.to_owned(),
            pass.to_owned(),
        );
        tasks.spawn(async move {
            for n in (lane..count).step_by(SEEDERS) {
                let (name, ical) = event(round, n);
                for _ in 0..100 {
                    let status = http
                        .put(format!("{collection}{name}"))
                        .basic_auth(&user, Some(&pass))
                        .header("Content-Type", "text/calendar")
                        .header("If-None-Match", "*")
                        .body(ical.clone())
                        .send()
                        .await
                        .expect("PUT")
                        .status();
                    if status == 400 {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        continue;
                    }
                    assert!(status.is_success(), "PUT {name}: {status}");
                    break;
                }
            }
        });
    }
    while let Some(done) = tasks.join_next().await {
        done.expect("a seeding lane");
    }
}

async fn read_whole(provider: &CalDavProvider, account: &AccountId, calendar: &CalendarId) {
    let first = provider
        .sync_events(account, calendar, None, whole())
        .await
        .expect("sync");
    let SyncUpdate::Snapshot { objects, present } = &first.update else {
        panic!("an empty token reads a snapshot");
    };
    assert_eq!(objects.len(), EVENTS, "every event is read");
    assert_eq!(present.len(), EVENTS, "and none past a page is called gone");
    assert!(!first.next_cursor.as_str().is_empty(), "a cursor to hold");
}

async fn run(addr: &str, user: &str, pass: &str, changes: usize) {
    let provider = CalDavProvider::connect(CalDavConfig::new(
        format!("http://{addr}"),
        Credentials::Basic {
            username: user.to_owned(),
            password: pass.to_owned(),
        },
        engine_http::test_server::user_agent(),
    ))
    .await
    .expect("connect + discover");
    let account = AccountId::try_from("truncated-listing-live").unwrap();
    let created = provider
        .create_calendar(&account, &NewCalendar::new("Truncated listing"))
        .await
        .expect("a throwaway calendar");
    let calendar = created.id.clone();
    let collection = format!("http://{addr}{}", calendar.as_str());
    let http = reqwest::Client::new();

    let proof = async {
        seed(&http, &collection, user, pass, "a", EVENTS).await;
        read_whole(&provider, &account, &calendar).await;

        // The change set after a held token is cut into pages the same way.
        let held = provider
            .sync_events(&account, &calendar, None, whole())
            .await
            .expect("sync")
            .next_cursor;
        seed(&http, &collection, user, pass, "b", changes).await;
        let delta = provider
            .sync_events(&account, &calendar, Some(&held), whole())
            .await
            .expect("delta");
        let SyncUpdate::Delta {
            changed, removed, ..
        } = &delta.update
        else {
            panic!("a held token reads a delta");
        };
        assert_eq!(changed.len(), changes, "every change is read");
        assert_eq!(removed.as_slice(), []);
    };
    // The calendar goes whether or not the proof held.
    let outcome = std::panic::AssertUnwindSafe(proof).catch_unwind().await;
    let _ = http
        .delete(&collection)
        .basic_auth(user, Some(pass))
        .send()
        .await;
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

#[tokio::test]
async fn stalwart_a_calendar_past_the_listing_limit_is_read_whole() {
    let Some(harness) = Harness::from_env() else {
        eprintln!("skipping: STALWART_HTTP_ADDR unset");
        return;
    };
    harness
        .wait_until_ready(Duration::from_secs(30))
        .expect("harness ready");
    run(
        &harness.http_addr,
        &harness.account,
        &harness.password,
        EVENTS,
    )
    .await;
}

#[tokio::test]
async fn sabredav_a_calendar_past_the_listing_limit_is_read_whole() {
    let Ok(addr) = std::env::var("SABREDAV_HTTP_ADDR") else {
        eprintln!("skipping: SABREDAV_HTTP_ADDR unset");
        return;
    };
    let user = std::env::var("SABREDAV_USER").unwrap_or_else(|_| "alice@test.local".to_owned());
    let pass = std::env::var("SABREDAV_PASS").unwrap_or_else(|_| "sabredav-alice-pw".to_owned());
    run(&addr, &user, &pass, EVENTS).await;
}

#[tokio::test]
async fn nextcloud_a_calendar_past_the_listing_limit_is_read_whole() {
    let Ok(addr) = std::env::var("NEXTCLOUD_HTTP_ADDR") else {
        eprintln!("skipping: NEXTCLOUD_HTTP_ADDR unset");
        return;
    };
    let user = std::env::var("NEXTCLOUD_USER").unwrap_or_else(|_| "alice".to_owned());
    let pass = std::env::var("NEXTCLOUD_PASS").unwrap_or_else(|_| "nextcloud-alice-pw".to_owned());
    run(&addr, &user, &pass, SLOW_DELTA).await;
}
