//! The room listing: asked only where a collection offers a search on `calendar-user-type`.
//! The `*-rooms` and `room-search-rfc` fixtures are written to the RFCs (neither harness server
//! has a room directory: Nextcloud's rooms collection exists and is empty, and offers no such
//! search); the Nextcloud ones are what it answered.

use std::sync::Arc;

use engine_core::ids::AccountId;
use engine_provider::{IgnoreConnectSteps, Provider, RoomCoverage};

use super::*;
use crate::test_support::{Replay, ok, options, status};

const DELEGATION_NEXTCLOUD: &str =
    include_str!("../tests/fixtures/shared-delegation-nextcloud.xml");
const NEXTCLOUD_PRINCIPAL: &str = include_str!("../tests/fixtures/principal-outbox-nextcloud.xml");
const NEXTCLOUD_PROPERTIES: &str =
    include_str!("../tests/fixtures/principal-search-property-set-nextcloud.xml");
const NEXTCLOUD_NO_ROOMS: &str = include_str!("../tests/fixtures/room-search-nextcloud.xml");
const OFFERS_ROOMS: &str =
    include_str!("../tests/fixtures/principal-search-property-set-rooms.xml");
const ROOMS: &str = include_str!("../tests/fixtures/room-search-rfc.xml");
const COLLECTIONS: &str = r#"<d:multistatus xmlns:d="DAV:"><d:response><d:href>/remote.php/dav/principals/users/alice/</d:href><d:propstat><d:prop><d:principal-collection-set><d:href>/principals/</d:href></d:principal-collection-set></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#;

async fn connect(replay: Arc<Replay>) -> crate::provider::CalDavProvider {
    crate::provider::CalDavProvider::with_executor(
        Box::new(replay),
        "/remote.php/dav",
        &IgnoreConnectSteps,
    )
    .await
    .expect("discovery")
}

fn root() -> String {
    r#"<d:multistatus xmlns:d="DAV:"><d:response><d:href>/</d:href><d:propstat><d:prop><d:current-user-principal><d:href>/remote.php/dav/principals/users/alice/</d:href></d:current-user-principal></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#.to_owned()
}

fn account() -> AccountId {
    AccountId::try_from("acct").unwrap()
}

fn connecting() -> Vec<crate::transport::HttpResponse> {
    vec![
        ok(&root()),
        ok(NEXTCLOUD_PRINCIPAL),
        options(Some("1, 3, calendar-access, calendar-auto-schedule")),
    ]
}

#[tokio::test]
async fn rooms_are_listed_from_the_principals_a_search_on_user_type_finds() {
    let mut responses = connecting();
    responses.extend([ok(COLLECTIONS), status(200, OFFERS_ROOMS), ok(ROOMS)]);
    let replay = Arc::new(Replay::new(responses));
    let provider = connect(Arc::clone(&replay)).await;

    let list = provider
        .rooms()
        .expect("an account that schedules")
        .list_rooms(&account())
        .await
        .unwrap();

    // The room with no `mailto:` address is not invitable and is left out.
    let rooms: Vec<(&str, Option<&str>)> = list
        .rooms
        .iter()
        .map(|room| (room.address.as_str(), room.name.as_deref()))
        .collect();
    assert_eq!(
        rooms,
        [
            ("boardroom@test.local", Some("Boardroom")),
            ("Annexe@test.local", Some("Annexe"))
        ]
    );
    assert_eq!(list.coverage, RoomCoverage::VisibleOnly);
    let reads = replay.reads();
    let search = &reads.last().unwrap().3;
    assert!(search.contains("principal-property-search") && search.contains(">ROOM<"));
}

#[tokio::test]
async fn a_server_that_does_not_offer_the_search_lists_no_rooms_and_is_not_asked() {
    // Nextcloud's own answers: it offers only `displayname` and `email-address`, and answers a
    // search on `calendar-user-type` with an empty listing, which would read as "no rooms".
    let mut responses = connecting();
    responses.push(ok(DELEGATION_NEXTCLOUD));
    responses.extend((0..4).map(|_| status(200, NEXTCLOUD_PROPERTIES)));
    responses.push(ok(NEXTCLOUD_NO_ROOMS));
    let replay = Arc::new(Replay::new(responses));
    let provider = connect(Arc::clone(&replay)).await;

    let list = provider
        .rooms()
        .unwrap()
        .list_rooms(&account())
        .await
        .unwrap();

    assert_eq!(list.rooms.len(), 0);
    assert_eq!(list.coverage, RoomCoverage::NotListed);
    let reads = replay.reads();
    assert!(
        reads
            .iter()
            .all(|(_, _, _, body)| !body.contains("principal-property-search")),
        "no search was sent"
    );
}

#[tokio::test]
async fn which_collections_offer_the_search_is_asked_once() {
    let mut responses = connecting();
    responses.extend([
        ok(COLLECTIONS),
        status(200, OFFERS_ROOMS),
        ok(ROOMS),
        ok(ROOMS),
    ]);
    let replay = Arc::new(Replay::new(responses));
    let provider = connect(Arc::clone(&replay)).await;
    let rooms = provider.rooms().unwrap();
    rooms.list_rooms(&account()).await.unwrap();
    let after_first = replay.reads().len();
    rooms.list_rooms(&account()).await.unwrap();
    assert_eq!(
        replay.reads().len(),
        after_first + 1,
        "only the search is repeated"
    );
}

#[test]
fn offers_reads_the_property_names_a_collection_can_be_searched_on() {
    assert!(offers(OFFERS_ROOMS, "calendar-user-type"));
    assert!(!offers(NEXTCLOUD_PROPERTIES, "calendar-user-type"));
    assert!(!offers("<not-xml", "calendar-user-type"));
}

#[tokio::test]
async fn a_principal_that_refuses_the_collection_question_lists_no_rooms() {
    for refusal in [403, 404] {
        let mut responses = connecting();
        responses.push(status(refusal, ""));
        let provider = connect(Arc::new(Replay::new(responses))).await;
        let list = provider
            .rooms()
            .unwrap()
            .list_rooms(&account())
            .await
            .unwrap();
        assert_eq!(list.rooms.len(), 0);
        assert_eq!(list.coverage, RoomCoverage::NotListed, "{refusal}");
    }
    let mut responses = connecting();
    responses.push(status(500, ""));
    let provider = connect(Arc::new(Replay::new(responses))).await;
    assert!(
        provider
            .rooms()
            .unwrap()
            .list_rooms(&account())
            .await
            .is_err()
    );
}
