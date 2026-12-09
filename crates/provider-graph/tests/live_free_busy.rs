//! Gated live checks of free/busy and the room listing against Microsoft rather than a fixture.
//!
//! Reads only: nothing here creates an event or invites anyone. Both arms run in one invocation
//! because the claim is the difference: a work or school account is answered, a personal one is
//! refused with `InvalidState` before any request that would fail. Each arm skips without its
//! token, and says so.
//!
//! The work arm asks about the account itself (a real answer: busy times or none, never an
//! error), and about an address that does not exist in its own domain (never `Answered`, so never
//! free). It prints reasons and counts, never an address or a token.
//!
//! ```sh
//! T=tools/graph-oauth/.local
//! token() { python3 -c "import json;print(json.load(open('$1'))['access_token'])"; }
//! cargo run --manifest-path tools/graph-oauth/Cargo.toml -- refresh
//! cargo run --manifest-path tools/graph-oauth/Cargo.toml -- refresh --profile m365
//! GRAPH_PERSONAL_ACCESS_TOKEN="$(token $T/tokens.json)" \
//! GRAPH_WORK_ACCESS_TOKEN="$(token $T/tokens-m365.json)" \
//!   cargo test -p provider-graph --test live_free_busy -- --nocapture
//! ```

use engine_core::{
    calendar::UtcRange,
    error::FailureClass,
    ids::{AccountId, MailboxId},
    time::UtcDateTime,
};
use engine_http::RetryConfig;
use engine_provider::{
    BusyUnknown, CalendarAddress, FreeBusyQuery, PersonBusy, Provider, RoomCoverage,
};
use engine_tls::TlsClientConfig;
use provider_graph::{GraphClient, GraphProvider};

fn provider(variable: &str) -> Option<GraphProvider> {
    let token = std::env::var(variable)
        .ok()
        .filter(|token| !token.is_empty())?;
    let client = GraphClient::connect(
        token,
        &TlsClientConfig::bundled(),
        &RetryConfig::default(),
        &engine_http::test_server::user_agent(),
    )
    .expect("a Graph client");
    Some(GraphProvider::new(
        client,
        MailboxId::try_from("inbox").unwrap(),
    ))
}

fn account() -> AccountId {
    AccountId::try_from("live").unwrap()
}

/// Tomorrow's working day and the day after, as one range.
fn range() -> UtcRange {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let day = 24 * 60 * 60;
    let start = (now / day + 1) * day;
    let at = |secs: u64| {
        let secs = i64::try_from(secs).unwrap();
        let text = time_text(secs);
        UtcDateTime::parse_rfc3339(&text).unwrap()
    };
    UtcRange::new(at(start), at(start + 2 * day)).unwrap()
}

/// `secs` since the epoch as `YYYY-MM-DDT00:00:00Z` (whole days only).
fn time_text(secs: i64) -> String {
    let days = secs / 86_400;
    // Civil-from-days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T00:00:00Z")
}

#[tokio::test]
async fn a_work_account_is_answered_and_a_personal_one_is_refused() {
    let personal = provider("GRAPH_PERSONAL_ACCESS_TOKEN");
    let work = provider("GRAPH_WORK_ACCESS_TOKEN");
    if personal.is_none() && work.is_none() {
        eprintln!("skipping: set GRAPH_PERSONAL_ACCESS_TOKEN and GRAPH_WORK_ACCESS_TOKEN");
        return;
    }
    if let Some(provider) = personal {
        let me = CalendarAddress::parse("someone@example.com").unwrap();
        let query = FreeBusyQuery::new(range(), [me]).unwrap();
        let error = provider
            .free_busy()
            .expect("the accessor is not conditional")
            .busy_times(&account(), &query)
            .await
            .expect_err("a personal account has no free/busy");
        assert_eq!(error.class(), FailureClass::InvalidState);
        let error = provider
            .rooms()
            .expect("the accessor is not conditional")
            .list_rooms(&account())
            .await
            .expect_err("a personal account has no rooms");
        assert_eq!(error.class(), FailureClass::InvalidState);
        eprintln!("personal account: refused as InvalidState, both calls");
    } else {
        eprintln!("!! NOT VERIFIED: the personal arm (GRAPH_PERSONAL_ACCESS_TOKEN unset)");
    }
    let Some(provider) = work else {
        eprintln!("!! NOT VERIFIED: the work arm (GRAPH_WORK_ACCESS_TOKEN unset)");
        return;
    };

    let identities = provider.sender_identities(&account()).await.unwrap();
    let own = CalendarAddress::parse(&identities[0].address.email).unwrap();
    let domain = own.as_str().rsplit_once('@').unwrap().1.to_owned();
    let nobody = CalendarAddress::parse(&format!("no-such-person-zz9@{domain}")).unwrap();
    // No directory holds this, and `.example` never resolves.
    let nowhere = CalendarAddress::parse("nobody@nowhere-zz9.example").unwrap();
    let query =
        FreeBusyQuery::new(range(), [own.clone(), nobody.clone(), nowhere.clone()]).unwrap();
    let report = provider
        .free_busy()
        .unwrap()
        .busy_times(&account(), &query)
        .await
        .expect("the work account is answered");

    let Some(PersonBusy::Answered { window, .. }) = report.get(&own) else {
        panic!("the account's own free/busy was not answered");
    };
    assert_eq!(window, query.range());
    // Observed: `5016` for a missing mailbox in the tenant's own domain, which is not told
    // apart from another organisation, and `5009` for an address in no directory.
    for (who, expected) in [
        (&nobody, BusyUnknown::NotAnswered),
        (&nowhere, BusyUnknown::NotFound),
    ] {
        let Some(PersonBusy::Unknown {
            reason,
            server_status,
        }) = report.get(who)
        else {
            panic!("an address nobody has must not be answered");
        };
        eprintln!("an address nobody has: {reason:?}, code {server_status:?}");
        assert_eq!(*reason, expected);
    }

    let rooms = provider
        .rooms()
        .unwrap()
        .list_rooms(&account())
        .await
        .expect("the work account lists rooms");
    assert_eq!(rooms.coverage, RoomCoverage::VisibleOnly);
    eprintln!("work account: {} rooms listed", rooms.rooms.len());
    if let Some(room) = rooms.rooms.first() {
        let query = FreeBusyQuery::new(range(), [room.address.clone()]).unwrap();
        let report = provider
            .free_busy()
            .unwrap()
            .busy_times(&account(), &query)
            .await
            .unwrap();
        eprintln!(
            "a room asked like a person: {:?}",
            report
                .get(&room.address)
                .map(|b| matches!(b, PersonBusy::Answered { .. }))
        );
    }
    eprintln!("!! NOT VERIFIED: a resource attendee on a write (no invitation is sent from here)");
}
