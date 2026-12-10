//! Gated live integration: the calendar a server files new scheduling messages in
//! (`schedule-default-calendar-URL`, RFC 6638 §9.2) is the one listing marks as the default, on
//! each CalDAV harness. Each test skips unless its server's address is set, so the offline
//! `cargo test --workspace` stays green.

use core::time::Duration;
use std::time::Duration as StdDuration;

use engine_core::{calendar::Calendar, ids::AccountId, sync::SyncUpdate};
use engine_provider::CalendarSync;
use provider_caldav::{CalDavConfig, CalDavProvider, Credentials};
use stalwart_harness::Harness;

/// Connects with Basic credentials, retrying briefly so a just-started container is tolerated.
async fn connect(url: String, user: String, pass: String) -> CalDavProvider {
    let config = CalDavConfig::new(
        url,
        Credentials::Basic {
            username: user,
            password: pass,
        },
        engine_http::test_server::user_agent(),
    );
    let mut last_err = None;
    for _ in 0..15 {
        match CalDavProvider::connect(config.clone()).await {
            Ok(provider) => return provider,
            Err(err) => {
                last_err = Some(err);
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
    }
    panic!("could not connect: {last_err:?}");
}

/// The calendars one listing returns.
async fn listed(provider: &CalDavProvider) -> Vec<Calendar> {
    let account = AccountId::try_from("default-calendar-live").unwrap();
    let listing = provider
        .sync_calendars(&account, None)
        .await
        .expect("calendar listing");
    match listing.sync.update {
        SyncUpdate::Snapshot { objects, .. } => objects,
        other @ SyncUpdate::Delta { .. } => panic!("a calendar listing is a snapshot: {other:?}"),
    }
}

/// Exactly one listed calendar is the default, and its collection is the one whose path ends
/// in `segment`.
fn the_default_is(calendars: &[Calendar], segment: &str) {
    let defaults: Vec<_> = calendars.iter().filter(|c| c.is_default).collect();
    let shown: Vec<_> = calendars
        .iter()
        .map(|c| (c.id.as_str(), c.is_default))
        .collect();
    assert_eq!(defaults.len(), 1, "one default among {shown:?}");
    let id = defaults[0].id.as_str().trim_end_matches('/');
    assert!(
        id.ends_with(&format!("/{segment}")),
        "the default is {id}, not the {segment} collection: {shown:?}"
    );
}

#[tokio::test]
async fn stalwart_marks_its_default_calendar() {
    let Some(harness) = Harness::from_env() else {
        eprintln!("skipping stalwart_marks_its_default_calendar: STALWART_HTTP_ADDR unset");
        return;
    };
    harness
        .wait_until_ready(StdDuration::from_secs(30))
        .expect("harness ready");
    let provider = connect(
        format!("http://{}", harness.http_addr),
        harness.account.clone(),
        harness.password.clone(),
    )
    .await;
    the_default_is(&listed(&provider).await, "default");
}

/// The SabreDAV harness runs without the scheduling plugin (`sabredav_reports_no_scheduling`): its
/// principal answers the same `PROPFIND` with `404 Not Found` for `schedule-default-calendar-URL`
/// and `schedule-inbox-URL` alike, so no calendar is marked. Nextcloud, which is SabreDAV with the
/// plugin, answers the same request with its default.
#[tokio::test]
async fn sabredav_without_scheduling_marks_no_calendar() {
    let Ok(addr) = std::env::var("SABREDAV_HTTP_ADDR") else {
        eprintln!(
            "skipping sabredav_without_scheduling_marks_no_calendar: SABREDAV_HTTP_ADDR unset"
        );
        return;
    };
    let user = std::env::var("SABREDAV_USER").unwrap_or_else(|_| "alice@test.local".to_owned());
    let pass = std::env::var("SABREDAV_PASS").unwrap_or_else(|_| "sabredav-alice-pw".to_owned());
    let provider = connect(format!("http://{addr}"), user, pass).await;
    let calendars = listed(&provider).await;
    assert!(!calendars.is_empty(), "the harness lists calendars");
    assert!(
        calendars.iter().all(|c| !c.is_default),
        "a server that names no default has none marked: {:?}",
        calendars
            .iter()
            .map(|c| (c.id.as_str(), c.is_default))
            .collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn nextcloud_marks_its_default_calendar() {
    let Ok(addr) = std::env::var("NEXTCLOUD_HTTP_ADDR") else {
        eprintln!("skipping nextcloud_marks_its_default_calendar: NEXTCLOUD_HTTP_ADDR unset");
        return;
    };
    let user = std::env::var("NEXTCLOUD_USER").unwrap_or_else(|_| "alice".to_owned());
    let pass = std::env::var("NEXTCLOUD_PASS").unwrap_or_else(|_| "nextcloud-alice-pw".to_owned());
    let provider = connect(format!("http://{addr}"), user, pass).await;
    the_default_is(&listed(&provider).await, "personal");
}
