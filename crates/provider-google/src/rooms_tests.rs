use engine_core::ids::AccountId;
use engine_provider::{Provider, RoomCoverage};

use crate::{
    GoogleCalendarProvider,
    test_support::{json, recording_client},
};

const LIST: &str = include_str!("../tests/fixtures/free_busy/calendar_list_rooms.json");

#[tokio::test]
async fn the_rooms_are_the_resource_calendars_in_the_calendar_list() {
    let (client, log) =
        recording_client(vec![("/calendar/v3/users/me/calendarList", Ok(json(LIST)))]);
    let provider = GoogleCalendarProvider::new(client);
    let list = provider
        .rooms()
        .expect("google lists the rooms in the list")
        .list_rooms(&AccountId::try_from("account-1").unwrap())
        .await
        .unwrap();

    assert_eq!(list.coverage, RoomCoverage::VisibleOnly);
    let rooms: Vec<_> = list
        .rooms
        .iter()
        .map(|room| {
            (
                room.address.as_str().to_owned(),
                room.name.clone(),
                room.capacity,
            )
        })
        .collect();
    assert_eq!(
        rooms,
        [
            (
                "c_1888adams@resource.calendar.google.com".to_owned(),
                Some("Adams (8)".to_owned()),
                None
            ),
            (
                "c_1888nameless@resource.calendar.google.com".to_owned(),
                None,
                None
            ),
        ]
    );
    let log = log.lock().unwrap();
    assert_eq!(log.len(), 1);
    assert!(
        log[0]
            .url
            .starts_with("https://google.test/calendar/v3/users/me/calendarList")
    );
}
