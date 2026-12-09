//! Gated live integration: free/busy through the scheduling outbox and the room listing, against
//! Stalwart (`STALWART_HTTP_ADDR`), Nextcloud (`NEXTCLOUD_HTTP_ADDR`) and SabreDAV
//! (`SABREDAV_HTTP_ADDR`), which cannot be asked.
//!
//! Each server that can be asked is given an event of the requester's own, far from any seed, and
//! asked about it with an address no server knows: the requester answers with the event's busy
//! time, the stranger is not found. Every scenario skips when its server's variable is unset, so
//! the offline suite stays green.

use core::time::Duration;

use engine_core::{
    calendar::{BusyKind, UtcRange},
    ids::{AccountId, Uid},
    time::{CalendarDateTime, UtcDateTime},
};
use engine_provider::{
    BusyUnknown, CalendarAddress, CalendarWrites, EventDeletion, EventDraft, FreeBusyQuery,
    PersonBusy, Provider, RoomCoverage,
};
use provider_caldav::{CalDavConfig, CalDavProvider, Credentials};
use stalwart_harness::Harness;

#[allow(dead_code)] // The shared helpers; this suite uses the calendar scaffolding only.
mod common;

async fn connect(addr: &str, user: &str, pass: &str) -> CalDavProvider {
    let config = CalDavConfig::new(
        format!("http://{addr}"),
        Credentials::Basic {
            username: user.to_owned(),
            password: pass.to_owned(),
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

fn at(text: &str) -> UtcDateTime {
    text.parse().unwrap()
}

fn who(address: &str) -> CalendarAddress {
    CalendarAddress::parse(address).unwrap()
}

/// Gives the requester an hour of busy time, asks about it, and removes it again.
async fn asks_about_an_event_of_the_requesters_own(
    on: &common::OnCalendar,
    account: &AccountId,
    requester: &str,
    uid: &str,
) {
    let _serial = common::serial_guard().await;
    let uid = Uid::new(uid).unwrap();
    common::pre_clean(on, account, &uid).await;
    let utc = |text: &str| CalendarDateTime::utc(text.parse().unwrap());
    on.create_event(
        account,
        &EventDraft::new(
            on.calendar_id(),
            uid.clone(),
            "Free/busy live",
            utc("2031-03-04T10:00:00"),
            utc("2031-03-04T11:00:00"),
            at("2031-03-01T00:00:00Z"),
        ),
    )
    .await
    .expect("create the event");

    let range = UtcRange::new(at("2031-03-04T08:00:00Z"), at("2031-03-04T12:00:00Z")).unwrap();
    let query = FreeBusyQuery::new(range, [who(requester), who("nobody-here@test.local")]).unwrap();
    let busy = on.free_busy().expect("the server can be asked");
    let report = busy.busy_times(account, &query).await;
    let later = UtcRange::new(at("2031-03-04T12:00:00Z"), at("2031-03-04T13:00:00Z")).unwrap();
    let after = busy
        .busy_times(
            account,
            &FreeBusyQuery::new(later, [who(requester)]).unwrap(),
        )
        .await;

    let _ = on
        .delete_event(
            account,
            None,
            &EventDeletion::unconditional(on.event_href(&uid).unwrap(), uid.clone()),
        )
        .await;

    let report = report.expect("a report");
    match report.get(&who(requester)).expect("asked") {
        PersonBusy::Answered { window, periods } => {
            assert_eq!(*window, range, "answered for the range asked");
            let spans: Vec<(String, BusyKind)> = periods
                .iter()
                .map(|p| (p.span.to_string(), p.kind.clone()))
                .collect();
            assert_eq!(
                spans,
                [(
                    "2031-03-04T10:00:00Z/2031-03-04T11:00:00Z".to_owned(),
                    BusyKind::Busy
                )]
            );
        }
        other => panic!("the requester is answered: {other:?}"),
    }
    assert!(
        matches!(
            report.get(&who("nobody-here@test.local")),
            Some(PersonBusy::Unknown {
                reason: BusyUnknown::NotFound,
                ..
            })
        ),
        "{:?}",
        report.get(&who("nobody-here@test.local"))
    );
    // A window after the event, which does not start at the first of the day: free, not busy.
    match after
        .expect("a report")
        .get(&who(requester))
        .expect("asked")
    {
        PersonBusy::Answered { periods, .. } => assert!(periods.is_empty(), "{periods:?}"),
        other => panic!("{other:?}"),
    }
}

/// Lists the rooms: the servers here have none, so this proves the question is asked and
/// answered, not that a room is found.
async fn lists_rooms_without_error(provider: &CalDavProvider, account: &AccountId) {
    let list = provider
        .rooms()
        .expect("a scheduling server")
        .list_rooms(account)
        .await
        .expect("the listing is answered");
    assert!(
        matches!(
            list.coverage,
            RoomCoverage::VisibleOnly | RoomCoverage::NotListed
        ),
        "{:?}",
        list.coverage
    );
}

#[tokio::test]
async fn stalwart_answers_free_busy_for_the_requester_and_not_found_for_a_stranger() {
    let Some(harness) = Harness::from_env() else {
        eprintln!("skipping stalwart free/busy: STALWART_HTTP_ADDR unset");
        return;
    };
    harness
        .wait_until_ready(Duration::from_secs(30))
        .expect("harness ready");
    let provider = connect(&harness.http_addr, &harness.account, &harness.password).await;
    let account = AccountId::try_from("free-busy-stalwart").unwrap();
    lists_rooms_without_error(&provider, &account).await;
    let on = common::OnCalendar::named(provider, &account, "default").await;
    asks_about_an_event_of_the_requesters_own(
        &on,
        &account,
        &harness.account,
        "free-busy-live-stalwart@test.local",
    )
    .await;
}

#[tokio::test]
async fn nextcloud_answers_free_busy_for_the_requester_and_not_found_for_a_stranger() {
    let Ok(addr) = std::env::var("NEXTCLOUD_HTTP_ADDR") else {
        eprintln!("skipping nextcloud free/busy: NEXTCLOUD_HTTP_ADDR unset");
        return;
    };
    let user = std::env::var("NEXTCLOUD_USER").unwrap_or_else(|_| "alice".to_owned());
    let pass = std::env::var("NEXTCLOUD_PASS").unwrap_or_else(|_| "nextcloud-alice-pw".to_owned());
    let provider = connect(&addr, &user, &pass).await;
    let account = AccountId::try_from("free-busy-nextcloud").unwrap();
    lists_rooms_without_error(&provider, &account).await;
    let on = common::OnCalendar::named(provider, &account, "harness").await;
    asks_about_an_event_of_the_requesters_own(
        &on,
        &account,
        "alice@test.local",
        "free-busy-live-nextcloud@test.local",
    )
    .await;
}

#[tokio::test]
async fn sabredav_without_scheduling_cannot_be_asked() {
    let Ok(addr) = std::env::var("SABREDAV_HTTP_ADDR") else {
        eprintln!("skipping sabredav free/busy: SABREDAV_HTTP_ADDR unset");
        return;
    };
    let user = std::env::var("SABREDAV_USER").unwrap_or_else(|_| "alice@test.local".to_owned());
    let pass = std::env::var("SABREDAV_PASS").unwrap_or_else(|_| "sabredav-alice-pw".to_owned());
    let provider = connect(&addr, &user, &pass).await;
    assert!(provider.free_busy().is_none());
    assert!(provider.rooms().is_none());
}
