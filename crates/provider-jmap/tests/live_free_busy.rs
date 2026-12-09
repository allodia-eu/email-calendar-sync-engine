//! Gated live free/busy and room listing (`FreeBusy` and `Rooms` for `JmapProvider`) against the
//! Stalwart harness. Skips with no `STALWART_HTTP_ADDR`.
//!
//! What only the server answers:
//!
//! - an ordinary user's `Principal/query` is refused (`forbidden`), so every address is found by
//!   reading the principals the account can see, and matched to its `calendarAddress`;
//! - `Principal/getAvailability` answers busy periods for the requester, for a person who shared a
//!   calendar (Dave) and for a group (the support mailbox), by explicit id, and for an address no
//!   principal has the report says `NotFound`;
//! - a range longer than `maxAvailabilityDuration` is `tooLarge` as one call, and the adapter's
//!   pieces, stitched, answer it whole, including events it created in the second and third piece;
//! - a room is invited as a participant of kind `location` and reads back as one, and the person
//!   beside it as no kind at all;
//! - the room listing is `VisibleOnly`, and holds no person or group (Stalwart v1 has no way to
//!   make a `location` principal, so the list is empty here).
//!
//! Alice's seed: the standup on Mondays 08:30 to 09:00 UTC from 2026-01-05, one event on
//! 2026-03-18 09:00 to 10:00 UTC, Dave's shared calendar holds 2026-07-20 09:00 to 10:00 UTC and
//! the support group's rota 2026-07-21 08:00 to 16:00 UTC.
//!
//! ```sh
//! STALWART_HTTP_ADDR=127.0.0.1:18080 \
//!   cargo test -p provider-jmap --test live_free_busy -- --nocapture
//! ```

mod common;

use common::*;
use engine_core::{
    calendar::{BusyKind, ParticipantKind, UtcRange},
    ids::Uid,
    time::UtcDateTime,
};
use engine_provider::{
    BusyUnknown, CalendarAddress, CalendarWrites, EventDraft, FreeBusyQuery, FreeBusyReport,
    Invitee, MeetingDraft, PersonBusy, Provider, RoomCoverage, SchedulingIdentity,
};
use provider_jmap::{Credentials, JmapClient, JmapConfig, JmapProvider, Request, capability};
use serde_json::json;
use stalwart_harness::Harness;

fn at(text: &str) -> UtcDateTime {
    UtcDateTime::parse_rfc3339(text).unwrap()
}

fn range(start: &str, end: &str) -> UtcRange {
    UtcRange::new(at(start), at(end)).unwrap()
}

async fn ask(provider: &JmapProvider, window: UtcRange, who: &[&str]) -> FreeBusyReport {
    let query = FreeBusyQuery::new(
        window,
        who.iter().map(|a| CalendarAddress::parse(a).unwrap()),
    )
    .unwrap();
    provider
        .free_busy()
        .expect("the harness offers availability")
        .busy_times(&account(), &query)
        .await
        .expect("busy times")
}

fn spans(busy: &PersonBusy) -> Vec<(String, String, BusyKind)> {
    let PersonBusy::Answered { periods, .. } = busy else {
        panic!("expected an answer, got {busy:?}");
    };
    periods
        .iter()
        .map(|p| {
            (
                p.span.start().to_string(),
                p.span.end().to_string(),
                p.kind.clone(),
            )
        })
        .collect()
}

fn busy(start: &str, end: &str) -> (String, String, BusyKind) {
    (start.to_owned(), end.to_owned(), BusyKind::Busy)
}

#[tokio::test]
async fn live_the_seeded_people_are_busy_when_the_server_says_and_the_rest_are_unknown_or_free() {
    let Some(provider) = setup("live_free_busy").await else {
        return;
    };
    let day = range("2026-03-18T00:00:00Z", "2026-03-19T00:00:00Z");
    let report = ask(
        &provider,
        day,
        &["alice@test.local", "Bob@test.local", "nobody@test.local"],
    )
    .await;
    // The requester herself, found as every other address is.
    assert!(matches!(
        &report.entries()[0].busy,
        PersonBusy::Answered { window, .. } if *window == day
    ));
    assert_eq!(
        spans(&report.entries()[0].busy),
        [busy("2026-03-18T09:00:00Z", "2026-03-18T10:00:00Z")]
    );
    // Bob has no event that day, and the server answered for the whole day: free.
    assert_eq!(spans(&report.entries()[1].busy), []);
    // The report keeps the spelling that was asked.
    assert_eq!(report.entries()[1].address.as_str(), "Bob@test.local");
    // No principal has this address, and an unknown address is never free.
    assert!(matches!(
        report.entries()[2].busy,
        PersonBusy::Unknown {
            reason: BusyUnknown::NotFound,
            ..
        }
    ));

    // Dave shared a calendar, and the support group has a rota.
    let july = range("2026-07-20T00:00:00Z", "2026-07-22T00:00:00Z");
    let report = ask(&provider, july, &["dave@test.local", "support@test.local"]).await;
    assert_eq!(
        spans(&report.entries()[0].busy),
        [busy("2026-07-20T09:00:00Z", "2026-07-20T10:00:00Z")]
    );
    assert_eq!(
        spans(&report.entries()[1].busy),
        [busy("2026-07-21T08:00:00Z", "2026-07-21T16:00:00Z")]
    );

    // A recurring event is expanded: three Mondays in January.
    let january = range("2026-01-05T00:00:00Z", "2026-01-20T00:00:00Z");
    let report = ask(&provider, january, &["alice@test.local"]).await;
    assert_eq!(
        spans(&report.entries()[0].busy),
        [
            busy("2026-01-05T08:30:00Z", "2026-01-05T09:00:00Z"),
            busy("2026-01-12T08:30:00Z", "2026-01-12T09:00:00Z"),
        ]
    );
}

const SECOND: &str = "jmap-free-busy-second@test.local";
const THIRD: &str = "jmap-free-busy-third@test.local";

#[tokio::test]
async fn live_a_range_over_the_servers_longest_is_asked_in_pieces_and_stitched() {
    let Some(harness) = Harness::from_env() else {
        eprintln!("skipping live_free_busy: STALWART_HTTP_ADDR unset");
        return;
    };
    let Some(provider) = setup("live_free_busy").await else {
        return;
    };
    let window = range("2026-01-01T00:00:00Z", "2028-03-01T00:00:00Z");

    // The server refuses the whole range as one call: the adapter's pieces are what answer it.
    let client = JmapClient::connect(JmapConfig::new(
        format!("http://{}", harness.http_addr),
        Credentials::basic(&harness.account, &harness.password),
        engine_http::test_server::user_agent(),
    ))
    .await
    .expect("connect a client");
    let account_id = client
        .session()
        .account_for(capability::PRINCIPALS_AVAILABILITY)
        .expect("availability account")
        .clone();
    let mut request = Request::new([
        capability::CORE,
        capability::PRINCIPALS,
        capability::PRINCIPALS_AVAILABILITY,
    ]);
    let call = request.invoke(
        "Principal/getAvailability",
        json!({
            "accountId": account_id, "id": "c",
            "utcStart": window.start().to_string(), "utcEnd": window.end().to_string(),
        }),
    );
    let refused = client.execute(&request).await.unwrap();
    assert!(
        matches!(
            refused.result(&call),
            Err(provider_jmap::JmapError::Method { error_type, .. }) if error_type == "tooLarge"
        ),
        "the range is longer than the server answers for in one call"
    );

    // One event in the second piece and one in the third, made through the provider's own write.
    for uid in [SECOND, THIRD] {
        pre_clean(&provider, uid).await;
    }
    let calendar = calendar(&provider).await;
    for (uid, start, end) in [
        (SECOND, "2027-06-01T10:00:00", "2027-06-01T11:00:00"),
        (THIRD, "2028-02-10T10:00:00", "2028-02-10T11:00:00"),
    ] {
        provider
            .create_event(
                &account(),
                &EventDraft::new(
                    calendar.clone(),
                    Uid::new(uid).unwrap(),
                    "Free/busy pieces",
                    amsterdam(start),
                    amsterdam(end),
                    stamp(),
                ),
            )
            .await
            .expect("create an event");
    }
    let report = ask(&provider, window, &["alice@test.local"]).await;
    // Cleaned before anything is asserted; an interrupted run's leftovers go at the next start.
    for uid in [SECOND, THIRD] {
        pre_clean(&provider, uid).await;
    }
    let entry = &report.entries()[0].busy;
    assert!(matches!(
        entry,
        PersonBusy::Answered { window: got, .. } if *got == window
    ));
    let seen = spans(entry);
    for expected in [
        busy("2026-03-18T09:00:00Z", "2026-03-18T10:00:00Z"),
        busy("2027-06-01T08:00:00Z", "2027-06-01T09:00:00Z"),
        busy("2028-02-10T09:00:00Z", "2028-02-10T10:00:00Z"),
    ] {
        assert!(seen.contains(&expected), "{expected:?} is in {seen:?}");
    }

    // Ten years need more pieces than the adapter will ask for: unknown, and no one is free.
    let report = ask(
        &provider,
        range("2026-01-01T00:00:00Z", "2036-01-01T00:00:00Z"),
        &["alice@test.local"],
    )
    .await;
    assert!(matches!(
        report.entries()[0].busy,
        PersonBusy::Unknown {
            reason: BusyUnknown::RangeTooLarge,
            ..
        }
    ));
}

#[tokio::test]
async fn live_the_room_listing_is_what_the_account_can_see_and_holds_no_person() {
    let Some(provider) = setup("live_free_busy").await else {
        return;
    };
    let rooms = provider
        .rooms()
        .expect("the harness lists principals")
        .list_rooms(&account())
        .await
        .expect("list the rooms");
    assert_eq!(rooms.coverage, RoomCoverage::VisibleOnly);
    // The principals the account sees are people and a group; none is a location.
    assert!(
        rooms.rooms.is_empty(),
        "no principal here is a location: {:?}",
        rooms.rooms
    );
}

const MEETING: &str = "jmap-free-busy-room@test.local";

#[tokio::test]
async fn live_a_room_is_invited_as_a_location_and_reads_back_as_one() {
    let Some(provider) = setup("live_free_busy").await else {
        return;
    };
    pre_clean(&provider, MEETING).await;
    let identity = |address: &str, name: &str| {
        SchedulingIdentity::named(CalendarAddress::parse(address).unwrap(), name)
    };
    let draft = EventDraft::new(
        calendar(&provider).await,
        Uid::new(MEETING).unwrap(),
        "Planning with a room",
        amsterdam("2027-03-02T10:00:00"),
        amsterdam("2027-03-02T11:00:00"),
        stamp(),
    )
    .meeting(MeetingDraft::new(
        identity("alice@test.local", "Alice"),
        vec![
            Invitee::required(identity("bob@test.local", "Bob")),
            Invitee::required(identity("boardroom@test.local", "Boardroom"))
                .with_kind(ParticipantKind::Location),
        ],
    ));
    provider
        .create_event(&account(), &draft)
        .await
        .expect("create the meeting");
    let made = require(&provider, MEETING).await;
    pre_clean(&provider, MEETING).await;
    let kind = |address: &str| {
        made.participants
            .iter()
            .find(|p| p.email.as_deref() == Some(address))
            .unwrap_or_else(|| panic!("{address} is a participant"))
            .kind
            .clone()
    };
    assert_eq!(
        kind("boardroom@test.local"),
        Some(ParticipantKind::Location)
    );
    // A person states no kind, and the server does not add one the adapter would read as a room.
    assert_ne!(kind("bob@test.local"), Some(ParticipantKind::Location));
}
