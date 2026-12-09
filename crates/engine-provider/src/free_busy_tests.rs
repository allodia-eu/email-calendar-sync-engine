use engine_core::{
    calendar::{BusyKind, BusyPeriod, UtcRange},
    time::UtcDateTime,
};

use super::*;

fn at(hour: u8) -> UtcDateTime {
    UtcDateTime::new(2026, 3, 2, hour, 0, 0).unwrap()
}

fn range(from: u8, to: u8) -> UtcRange {
    UtcRange::new(at(from), at(to)).unwrap()
}

fn who(local: &str) -> CalendarAddress {
    CalendarAddress::parse(&format!("{local}@example.com")).unwrap()
}

fn query(names: &[&str]) -> FreeBusyQuery {
    FreeBusyQuery::new(range(8, 18), names.iter().map(|n| who(n))).unwrap()
}

fn busy(from: u8, to: u8) -> BusyPeriod {
    BusyPeriod::new(range(from, to), BusyKind::Busy)
}

#[test]
fn an_empty_list_is_refused() {
    let err = FreeBusyQuery::new(range(8, 18), []).unwrap_err();
    assert_eq!(err, FreeBusyQueryError::NoAddresses);
    assert!(err.to_string().contains("at least one"));
}

#[test]
fn too_many_addresses_are_refused_without_echoing_them() {
    let many = (0..=FreeBusyQuery::MAX_ADDRESSES).map(|n| who(&format!("p{n}")));
    let err = FreeBusyQuery::new(range(8, 18), many).unwrap_err();
    assert_eq!(
        err,
        FreeBusyQueryError::TooManyAddresses {
            limit: 100,
            actual: 101
        }
    );
    assert!(!err.to_string().contains("example.com"));
}

#[test]
fn the_cap_counts_distinct_addresses() {
    let repeated = (0..FreeBusyQuery::MAX_ADDRESSES * 2).map(|n| who(&format!("p{}", n % 100)));
    let query = FreeBusyQuery::new(range(8, 18), repeated).unwrap();
    assert_eq!(query.addresses().len(), 100);
}

#[test]
fn addresses_are_deduplicated_in_asking_order() {
    let query = query(&["b", "a", "b", "c", "a"]);
    assert_eq!(query.addresses(), [who("b"), who("a"), who("c")]);
    assert_eq!(*query.range(), range(8, 18));
}

#[test]
fn an_unfilled_address_is_unknown_never_free() {
    let query = query(&["a", "b", "c"]);
    let mut builder = FreeBusyReport::builder(&query);
    assert!(builder.answered(&who("b"), range(8, 18), []));
    let report = builder.finish();
    assert_eq!(report.entries().len(), 3);
    for missing in ["a", "c"] {
        assert_eq!(
            report.get(&who(missing)),
            Some(&PersonBusy::Unknown {
                reason: BusyUnknown::NotAnswered,
                server_status: None
            })
        );
    }
    assert!(matches!(
        report.get(&who("b")),
        Some(PersonBusy::Answered { periods, .. }) if periods.is_empty()
    ));
}

#[test]
fn an_untouched_builder_answers_nobody() {
    let query = query(&["a", "b"]);
    let report = FreeBusyReport::builder(&query).finish();
    assert!(report.entries().iter().all(|entry| matches!(
        entry.busy,
        PersonBusy::Unknown {
            reason: BusyUnknown::NotAnswered,
            ..
        }
    )));
}

#[test]
fn entries_follow_asking_order_whatever_the_answer_order() {
    let query = query(&["a", "b", "c"]);
    let mut builder = FreeBusyReport::builder(&query);
    assert!(builder.unknown(&who("c"), BusyUnknown::NotFound, Some("3.7".into())));
    assert!(builder.answered(&who("a"), range(8, 18), [busy(9, 10)]));
    let report = builder.finish();
    let order: Vec<_> = report.entries().iter().map(|e| e.address.clone()).collect();
    assert_eq!(order, [who("a"), who("b"), who("c")]);
    assert_eq!(
        report.get(&who("c")),
        Some(&PersonBusy::Unknown {
            reason: BusyUnknown::NotFound,
            server_status: Some("3.7".into())
        })
    );
}

#[test]
fn an_answer_is_normalised_into_its_window() {
    let query = query(&["a"]);
    let mut builder = FreeBusyReport::builder(&query);
    assert!(builder.answered(
        &who("a"),
        range(9, 12),
        [busy(8, 10), busy(10, 11), busy(13, 14)],
    ));
    assert_eq!(
        builder.finish().get(&who("a")),
        Some(&PersonBusy::Answered {
            window: range(9, 12),
            periods: vec![busy(9, 11)]
        })
    );
}

#[test]
fn an_address_that_was_not_asked_is_refused_and_recorded_nowhere() {
    let query = query(&["a"]);
    let mut builder = FreeBusyReport::builder(&query);
    assert!(!builder.answered(&who("z"), range(8, 18), []));
    assert!(!builder.unknown(&who("z"), BusyUnknown::NotFound, None));
    let report = builder.finish();
    assert_eq!(report.entries().len(), 1);
    assert_eq!(report.get(&who("z")), None);
}

#[test]
fn a_later_answer_replaces_an_earlier_one() {
    let query = query(&["a"]);
    let mut builder = FreeBusyReport::builder(&query);
    assert!(builder.unknown(&who("a"), BusyUnknown::RangeTooLarge, None));
    assert!(builder.answered(&who("a"), range(8, 18), [busy(9, 10)]));
    assert!(matches!(
        builder.finish().get(&who("a")),
        Some(PersonBusy::Answered { .. })
    ));
}

fn cased(address: &str) -> CalendarAddress {
    CalendarAddress::parse(address).unwrap()
}

#[test]
fn addresses_differing_only_in_case_are_one_person() {
    let query = FreeBusyQuery::new(
        range(8, 18),
        [
            cased("Ana@example.com"),
            cased("ana@EXAMPLE.com"),
            cased("ben@example.com"),
        ],
    )
    .unwrap();
    assert_eq!(query.addresses().len(), 2);
    assert_eq!(
        query.addresses()[0].as_str(),
        cased("Ana@example.com").as_str()
    );
}

#[test]
fn an_answer_in_another_case_lands_on_the_asked_entry_and_keeps_the_asked_spelling() {
    let asked = cased("Ana@Example.com");
    let query = FreeBusyQuery::new(range(8, 18), [asked.clone()]).unwrap();
    let mut builder = FreeBusyReport::builder(&query);
    assert!(builder.answered(&cased("ana@example.com"), range(8, 18), [busy(9, 10)]));
    let report = builder.finish();
    assert_eq!(report.entries()[0].address, asked);
    assert!(matches!(
        report.get(&cased("ANA@example.com")),
        Some(PersonBusy::Answered { periods, .. }) if periods.len() == 1
    ));
    // And the other way round: asked in lower case, answered and looked up in upper case.
    let query = FreeBusyQuery::new(range(8, 18), [cased("ben@example.com")]).unwrap();
    let mut builder = FreeBusyReport::builder(&query);
    assert!(builder.unknown(
        &cased("BEN@EXAMPLE.COM"),
        BusyUnknown::NotPermitted,
        Some("403".into())
    ));
    let report = builder.finish();
    assert_eq!(report.entries()[0].address.as_str(), "ben@example.com");
    assert!(matches!(
        report.get(&cased("Ben@example.com")),
        Some(PersonBusy::Unknown {
            reason: BusyUnknown::NotPermitted,
            ..
        })
    ));
}
