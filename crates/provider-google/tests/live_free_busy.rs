//! Gated live checks of free/busy and the room listing against Google rather than a fixture.
//!
//! Reads only: nothing here creates an event or invites anyone. The personal arm asks about the
//! account itself (answered, over exactly the range asked), about addresses nobody has (never
//! answered, so never free), and about a range Google refuses (`RangeTooLarge`, not an error). The
//! room listing needs a Workspace account that has rooms in its calendar list, so it has an arm of
//! its own. Reasons and counts are printed, never an address or a token.
//!
//! ```sh
//! T=tools/google-oauth/.local
//! token() { python3 -c "import json;print(json.load(open('$1'))['access_token'])"; }
//! GOOGLE_TOKENS=$T/tokens.json cargo run -q --manifest-path tools/google-oauth/Cargo.toml -- refresh
//! GOOGLE_TOKENS=$T/tokens-workspace.json cargo run -q --manifest-path tools/google-oauth/Cargo.toml -- refresh
//! GOOGLE_ACCESS_TOKEN="$(token $T/tokens.json)" \
//! GOOGLE_WORKSPACE_ACCESS_TOKEN="$(token $T/tokens-workspace.json)" \
//!   cargo test -p provider-google --test live_free_busy -- --nocapture
//! ```
//!
//! A Workspace token whose refresh is refused needs an interactive `login` (a browser).

mod common;

use common::*;
use engine_core::{calendar::UtcRange, time::UtcDateTime};
use engine_provider::{
    BusyUnknown, CalendarAddress, CalendarWrites, FreeBusyQuery, PersonBusy, Provider, RoomCoverage,
};

fn range(from: &str, to: &str) -> UtcRange {
    UtcRange::new(
        UtcDateTime::parse_rfc3339(from).unwrap(),
        UtcDateTime::parse_rfc3339(to).unwrap(),
    )
    .unwrap()
}

#[tokio::test]
async fn a_calendar_is_answered_and_what_nobody_has_is_never_free() {
    let Some(token) = token() else {
        eprintln!("!! NOT VERIFIED: free/busy (GOOGLE_ACCESS_TOKEN unset)");
        return;
    };
    let provider = google_calendars(token);
    let own = provider
        .calendar_user_addresses(&account())
        .await
        .expect("the account's own address");
    let own = CalendarAddress::parse(own.addresses()[0].as_str()).unwrap();
    let nobody = CalendarAddress::parse("no-such-person-zz9@example.com").unwrap();
    let asked = range("2026-12-14T00:00:00Z", "2026-12-16T00:00:00Z");
    let query = FreeBusyQuery::new(asked, [own.clone(), nobody.clone()]).unwrap();
    let report = provider
        .free_busy()
        .expect("google can be asked")
        .busy_times(&account(), &query)
        .await
        .expect("free/busy");

    let Some(PersonBusy::Answered { window, .. }) = report.get(&own) else {
        panic!("the account's own free/busy was not answered");
    };
    assert_eq!(*window, asked);
    let Some(PersonBusy::Unknown {
        reason,
        server_status,
    }) = report.get(&nobody)
    else {
        panic!("an address nobody has must not be answered");
    };
    eprintln!("an address nobody has: {reason:?}, reason {server_status:?}");
    assert_eq!(*reason, BusyUnknown::NotFound);

    // Google refuses a long range; the answer is a report, not an error.
    let long =
        FreeBusyQuery::new(range("2026-01-01T00:00:00Z", "2030-01-01T00:00:00Z"), [own]).unwrap();
    let report = provider
        .free_busy()
        .unwrap()
        .busy_times(&account(), &long)
        .await
        .expect("a refused range is a report");
    assert!(matches!(
        report.entries()[0].busy,
        PersonBusy::Unknown {
            reason: BusyUnknown::RangeTooLarge,
            ..
        }
    ));
    eprintln!("!! NOT VERIFIED: a resource attendee on a write (no invitation is sent from here)");
}

#[tokio::test]
async fn a_workspace_account_lists_the_rooms_in_its_calendar_list() {
    let Some(token) = std::env::var("GOOGLE_WORKSPACE_ACCESS_TOKEN")
        .ok()
        .filter(|token| !token.is_empty())
    else {
        eprintln!("!! NOT VERIFIED: the room listing (GOOGLE_WORKSPACE_ACCESS_TOKEN unset)");
        return;
    };
    let provider = google_calendars(token);
    let list = provider
        .rooms()
        .expect("google lists rooms")
        .list_rooms(&account())
        .await
        .expect("the room listing");
    assert_eq!(list.coverage, RoomCoverage::VisibleOnly);
    eprintln!("workspace account: {} rooms listed", list.rooms.len());
    if list.rooms.is_empty() {
        eprintln!("!! NOT VERIFIED: a populated room list (no room in this calendar list)");
    }
    if let Some(room) = list.rooms.first() {
        let query = FreeBusyQuery::new(
            range("2026-12-14T00:00:00Z", "2026-12-16T00:00:00Z"),
            [room.address.clone()],
        )
        .unwrap();
        let report = provider
            .free_busy()
            .unwrap()
            .busy_times(&account(), &query)
            .await
            .unwrap();
        let answered = matches!(report.get(&room.address), Some(PersonBusy::Answered { .. }));
        eprintln!("a room asked like a person: answered = {answered}");
        assert!(answered);
    }
}
