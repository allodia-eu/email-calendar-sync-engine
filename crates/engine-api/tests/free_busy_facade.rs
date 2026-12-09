//! A host asking when people are busy names every type through `engine-api` alone.

use engine_api::{
    BusyKind, BusyPeriod, BusyUnknown, CalendarAddress, FreeBusyQuery, FreeBusyReport,
    ParticipantKind, PersonBusy, RoomCoverage, UtcDateTime, UtcRange, normalise_periods,
};

#[test]
fn the_facade_names_everything_a_free_busy_host_needs() {
    let at = |hour| UtcDateTime::new(2026, 3, 2, hour, 0, 0).unwrap();
    let window = UtcRange::new(at(8), at(18)).unwrap();
    let ana = CalendarAddress::parse("ana@example.com").unwrap();
    let ben = CalendarAddress::parse("ben@example.com").unwrap();
    let query = FreeBusyQuery::new(window, [ana.clone(), ben.clone()]).unwrap();

    let mut builder = FreeBusyReport::builder(&query);
    let busy = BusyPeriod::new(UtcRange::new(at(9), at(10)).unwrap(), BusyKind::Busy);
    builder.answered(&ana, window, normalise_periods([busy.clone()], &window));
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
    assert_ne!(RoomCoverage::Complete, RoomCoverage::VisibleOnly);
    assert_eq!(ParticipantKind::Resource.as_str(), "resource");
}
