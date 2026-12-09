use engine_core::{calendar::UtcRange, ids::AccountId, time::UtcDateTime};

use super::*;
use crate::{
    CalendarAddress, CalendarSync, CalendarWrites, Capabilities, ConnectionInfo, FreeBusy,
    FreeBusyQuery, FreeBusyReport, Provider, ProviderResult, Room, RoomCoverage, RoomList, Rooms,
};

fn account() -> AccountId {
    AccountId::try_from("account").unwrap()
}

fn address() -> CalendarAddress {
    CalendarAddress::parse("room@example.com").unwrap()
}

struct Asks;

#[async_trait]
impl FreeBusy for Asks {
    async fn busy_times(
        &self,
        _account: &AccountId,
        query: &FreeBusyQuery,
    ) -> ProviderResult<FreeBusyReport> {
        Ok(FreeBusyReport::builder(query).finish())
    }
}

#[async_trait]
impl Rooms for Asks {
    async fn list_rooms(&self, _account: &AccountId) -> ProviderResult<RoomList> {
        Ok(RoomList {
            rooms: vec![Room {
                address: address(),
                name: Some("Room".into()),
                capacity: Some(8),
            }],
            coverage: RoomCoverage::VisibleOnly,
        })
    }
}

#[async_trait]
impl Provider for Asks {
    fn connection_info(&self) -> ConnectionInfo {
        ConnectionInfo::new(Capabilities::none())
    }

    fn free_busy(&self) -> Option<&dyn FreeBusy> {
        Some(self)
    }

    fn rooms(&self) -> Option<&dyn Rooms> {
        Some(self)
    }
}

impl CalendarSync for Asks {}
impl crate::MailboxWrites for Asks {}
impl CalendarWrites for Asks {}

struct Silent;

#[async_trait]
impl Provider for Silent {
    fn connection_info(&self) -> ConnectionInfo {
        ConnectionInfo::new(Capabilities::none())
    }
}

impl CalendarSync for Silent {}
impl crate::MailboxWrites for Silent {}
impl CalendarWrites for Silent {}

/// Reaches the accessors through the blanket impl, as a host generic over `P: Provider` does; a
/// plain call on the box would deref to `dyn Provider` and pass with the forwards deleted.
fn reaches<P: Provider>(provider: &P) -> (bool, bool) {
    (provider.free_busy().is_some(), provider.rooms().is_some())
}

#[tokio::test]
async fn a_boxed_adapter_forwards_both_accessors() {
    let boxed: Box<dyn Provider> = Box::new(Asks);
    assert_eq!(reaches(&boxed), (true, true));

    let range = UtcRange::new(
        UtcDateTime::new(2026, 3, 2, 8, 0, 0).unwrap(),
        UtcDateTime::new(2026, 3, 2, 18, 0, 0).unwrap(),
    )
    .unwrap();
    let query = FreeBusyQuery::new(range, [address()]).unwrap();
    let report = boxed
        .as_ref()
        .free_busy()
        .unwrap()
        .busy_times(&account(), &query)
        .await
        .unwrap();
    assert_eq!(report.entries().len(), 1);
    let rooms = boxed.rooms().unwrap().list_rooms(&account()).await.unwrap();
    assert_eq!(rooms.coverage, RoomCoverage::VisibleOnly);
    assert_eq!(rooms.rooms[0].capacity, Some(8));
}

#[test]
fn an_adapter_that_cannot_ask_answers_none_through_the_box() {
    let boxed: Box<dyn Provider> = Box::new(Silent);
    assert_eq!(reaches(&boxed), (false, false));
}
