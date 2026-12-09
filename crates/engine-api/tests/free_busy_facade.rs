//! A host asking when people are busy names every type through `engine-api` alone.

use engine_api::{
    BusyKind, BusyPeriod, BusyUnknown, CalendarAddress, FreeBusy, FreeBusyEntry, FreeBusyQuery,
    FreeBusyQueryError, FreeBusyReport, FreeBusyReportBuilder, ParticipantKind, PersonBusy,
    Provider, Room, RoomCoverage, RoomList, Rooms, UtcDateTime, UtcRange, UtcRangeError,
    normalise_periods,
};

/// The two accessors a host reaches the capabilities through, named by their facade types.
fn _accessors(provider: &dyn Provider) -> (Option<&dyn FreeBusy>, Option<&dyn Rooms>) {
    (provider.free_busy(), provider.rooms())
}

#[test]
fn the_facade_names_everything_a_free_busy_host_needs() {
    let at = |hour| UtcDateTime::new(2026, 3, 2, hour, 0, 0).unwrap();
    let window = UtcRange::new(at(8), at(18)).unwrap();
    let ana = CalendarAddress::parse("ana@example.com").unwrap();
    let ben = CalendarAddress::parse("ben@example.com").unwrap();
    let query = FreeBusyQuery::new(window, [ana.clone(), ben.clone()]).unwrap();

    let mut builder: FreeBusyReportBuilder = FreeBusyReport::builder(&query);
    let busy = BusyPeriod::new(UtcRange::new(at(9), at(10)).unwrap(), BusyKind::Busy);
    assert!(builder.answered(&ana, window, normalise_periods([busy.clone()], &window)));
    let report = builder.finish();

    assert_eq!(
        report.get(&ana),
        Some(&PersonBusy::Answered {
            window,
            periods: vec![busy]
        })
    );
    assert!(matches!(
        report.get(&ben),
        Some(PersonBusy::Unknown {
            reason: BusyUnknown::NotAnswered,
            ..
        })
    ));
    let entry: &FreeBusyEntry = &report.entries()[0];
    assert_eq!(entry.address, ana);
    assert_eq!(
        FreeBusyQuery::new(window, []).unwrap_err(),
        FreeBusyQueryError::NoAddresses
    );
    assert_eq!(UtcRange::new(at(9), at(9)), Err(UtcRangeError::NotForward));
    let list = RoomList::new(vec![Room::new(ben)], RoomCoverage::Complete);
    assert_eq!(list.rooms.len(), 1);
    assert_ne!(RoomCoverage::Complete, RoomCoverage::VisibleOnly);
    assert_eq!(ParticipantKind::Resource.as_str(), "resource");
}
