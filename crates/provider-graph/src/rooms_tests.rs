use engine_core::{error::FailureClass, ids::AccountId};
use engine_provider::{CalendarAddress, Provider, RoomCoverage};

use crate::{
    GraphProvider,
    test_support::{fake_client_logged, json},
};

const ROOMS: &str = include_str!("../tests/fixtures/rooms/find_rooms.json");
const ORGANIZATION: &str = include_str!("../tests/fixtures/organization/organization.json");
const MSA_REFUSAL: &str = include_str!("../tests/fixtures/error/organization_msa_unsupported.json");

fn account() -> AccountId {
    AccountId::try_from("account-1").unwrap()
}

#[tokio::test]
async fn rooms_are_read_from_the_beta_listing_as_visible_only() {
    let (client, _, requests) = fake_client_logged(vec![
        ("/organization", Ok(json(ORGANIZATION))),
        ("/findRooms", Ok(json(ROOMS))),
    ]);
    let provider = GraphProvider::new(client, "folder-inbox".try_into().unwrap());
    let list = provider
        .rooms()
        .expect("graph lists rooms")
        .list_rooms(&account())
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
                "adams@example.com".to_owned(),
                Some("Conf Room Adams".to_owned()),
                None
            ),
            (
                "baker@example.com".to_owned(),
                Some("Conf Room Baker".to_owned()),
                None
            ),
            ("hood@example.com".to_owned(), None, None),
        ]
    );
    assert!(CalendarAddress::parse("adams@example.com").is_ok());
    let requests = requests.lock().unwrap();
    assert!(
        requests
            .iter()
            .any(|r| r.0 == "GET" && r.1 == "https://graph.test/me/findRooms"),
        "{requests:?}"
    );
}

#[tokio::test]
async fn a_personal_account_has_no_rooms_to_list() {
    let (client, _, requests) = fake_client_logged(vec![
        ("/organization", Err((400, json(MSA_REFUSAL)))),
        ("/findRooms", Ok(json(ROOMS))),
    ]);
    let provider = GraphProvider::new(client, "folder-inbox".try_into().unwrap());
    let error = provider
        .rooms()
        .unwrap()
        .list_rooms(&account())
        .await
        .unwrap_err();
    assert_eq!(error.class(), FailureClass::InvalidState);
    assert!(
        requests
            .lock()
            .unwrap()
            .iter()
            .all(|r| !r.1.contains("findRooms"))
    );
}
