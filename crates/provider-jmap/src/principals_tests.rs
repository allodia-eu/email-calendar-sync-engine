//! Principals offline: reading a listing and the rooms in it. The directory is the harness's
//! (`principal_get_directory_response.json`), which holds no room; the room shapes are the draft's.

use engine_provider::{CalendarAddress, Provider, RoomCoverage};
use serde_json::{Value, json};

use super::{named, parse};
use crate::provider::provider_test_support::{FakeExecutor, account, fixture, over};

fn directory() -> Value {
    fixture("principal_get_directory_response.json")["methodResponses"][0][1].clone()
}

fn room(id: &str, kind: &str, name: &str, address: &str, capacity: &Value) -> Value {
    json!({
        "id": id, "type": kind, "name": name, "capacity": capacity,
        "capabilities": { "urn:ietf:params:jmap:calendars": {
            "accountId": id, "mayGetAvailability": true, "calendarAddress": address
        } }
    })
}

#[test]
fn the_calendar_address_loses_its_scheme_and_is_matched_whatever_its_case() {
    let principals = parse(&directory());
    assert_eq!(principals.len(), 4);
    let bob = named(&principals, "BOB@test.local").unwrap();
    assert_eq!((bob.id.as_str(), bob.kind.as_str()), ("d", "individual"));
    assert_eq!(
        named(&principals, "mailto:alice@test.local").unwrap().id,
        "c"
    );
    assert!(named(&principals, "ob@test.local").is_none());
    assert!(named(&principals, "nobody@test.local").is_none());
}

#[tokio::test]
async fn the_rooms_are_the_location_principals_with_an_address_and_say_they_are_what_is_visible() {
    let mut list = directory();
    list["list"].as_array_mut().unwrap().extend([
        room(
            "r1",
            "location",
            "Boardroom",
            "mailto:boardroom@test.local",
            &json!(12),
        ),
        // Stalwart names a principal by its login.
        room(
            "r2",
            "location",
            "huddle@test.local",
            "mailto:huddle@test.local",
            &json!(null),
        ),
        room(
            "r3",
            "resource",
            "Projector",
            "mailto:projector@test.local",
            &json!(null),
        ),
        json!({ "id": "r4", "type": "location", "name": "No calendar", "capabilities": {} }),
    ]);
    let answer = json!({ "methodResponses": [["Principal/get", list, "0"]], "sessionState": "s" });
    let exec = FakeExecutor::from_session(&fixture("session_shared_accounts.json"), vec![answer])
        .expecting(vec![vec![(
            "Principal/get",
            json!({
                "accountId": "c",
                "ids": null,
                "properties": ["id", "type", "name", "capacity", "capabilities"],
            }),
        )]]);
    let (provider, exec) = over(exec);
    let rooms = provider
        .rooms()
        .unwrap()
        .list_rooms(&account())
        .await
        .unwrap();
    exec.all_expected_were_sent();
    assert_eq!(rooms.coverage, RoomCoverage::VisibleOnly);
    let listed: Vec<_> = rooms
        .rooms
        .iter()
        .map(|r| (r.address.as_str(), r.name.as_deref(), r.capacity))
        .collect();
    assert_eq!(
        listed,
        [
            ("boardroom@test.local", Some("Boardroom"), Some(12)),
            ("huddle@test.local", None, None),
        ]
    );
    assert_eq!(
        rooms.rooms[0].address,
        CalendarAddress::parse("boardroom@test.local").unwrap()
    );
}

#[tokio::test]
async fn a_server_that_does_not_know_capacity_lists_the_rooms_without_it() {
    let mut list = directory();
    list["list"].as_array_mut().unwrap().push(room(
        "r1",
        "location",
        "Boardroom",
        "mailto:boardroom@test.local",
        &json!(null),
    ));
    let unknown = json!({ "methodResponses": [
        ["error", { "type": "invalidArguments" }, "0"]
    ], "sessionState": "s" });
    let answer = json!({ "methodResponses": [["Principal/get", list, "0"]], "sessionState": "s" });
    let get = |properties: Value| {
        vec![(
            "Principal/get",
            json!({ "accountId": "c", "ids": null, "properties": properties }),
        )]
    };
    let exec = FakeExecutor::from_session(
        &fixture("session_shared_accounts.json"),
        vec![unknown, answer],
    )
    .expecting(vec![
        get(json!(["id", "type", "name", "capacity", "capabilities"])),
        get(json!(["id", "type", "name", "capabilities"])),
    ]);
    let (provider, exec) = over(exec);
    let rooms = provider
        .rooms()
        .unwrap()
        .list_rooms(&account())
        .await
        .unwrap();
    exec.all_expected_were_sent();
    assert_eq!(rooms.rooms.len(), 1);
}

#[tokio::test]
async fn a_listing_the_server_refuses_is_an_error_not_an_empty_list() {
    let refused = json!({ "methodResponses": [
        ["error", { "type": "forbidden" }, "0"]
    ], "sessionState": "s" });
    let (provider, _) = over(FakeExecutor::from_session(
        &fixture("session_shared_accounts.json"),
        vec![refused],
    ));
    assert!(
        provider
            .rooms()
            .unwrap()
            .list_rooms(&account())
            .await
            .is_err()
    );
}
