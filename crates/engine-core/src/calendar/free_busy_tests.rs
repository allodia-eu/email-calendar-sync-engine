use super::*;

fn at(hour: u8, minute: u8) -> UtcDateTime {
    UtcDateTime::new(2026, 3, 2, hour, minute, 0).unwrap()
}

fn range(from: (u8, u8), to: (u8, u8)) -> UtcRange {
    UtcRange::new(at(from.0, from.1), at(to.0, to.1)).unwrap()
}

fn period(from: (u8, u8), to: (u8, u8), kind: BusyKind) -> BusyPeriod {
    BusyPeriod::new(range(from, to), kind)
}

#[test]
fn a_range_must_run_forward() {
    assert_eq!(
        UtcRange::new(at(9, 0), at(9, 0)),
        Err(UtcRangeError::NotForward)
    );
    assert_eq!(
        UtcRange::new(at(10, 0), at(9, 0)),
        Err(UtcRangeError::NotForward)
    );
    assert_eq!(range((9, 0), (10, 0)).start(), at(9, 0));
    assert_eq!(range((9, 0), (10, 0)).end(), at(10, 0));
    assert!(UtcRangeError::NotForward.to_string().contains("before"));
}

#[test]
fn intersection_and_containment() {
    let day = range((8, 0), (18, 0));
    assert_eq!(
        day.intersection(&range((17, 0), (20, 0))),
        Some(range((17, 0), (18, 0)))
    );
    assert_eq!(
        day.intersection(&range((18, 0), (19, 0))),
        None,
        "touching shares no instant"
    );
    assert_eq!(day.intersection(&range((19, 0), (20, 0))), None);
    assert!(day.contains(&range((8, 0), (18, 0))));
    assert!(!day.contains(&range((7, 0), (9, 0))));
    assert_eq!(day.to_string(), "2026-03-02T08:00:00Z/2026-03-02T18:00:00Z");
}

#[test]
fn kinds_have_canonical_names_and_keep_unknown_values() {
    assert_eq!(BusyKind::OutOfOffice.as_str(), "out-of-office");
    assert_eq!(BusyKind::WorkingElsewhere.as_str(), "working-elsewhere");
    let other = BusyKind::from_wire("x-custom");
    assert_eq!(other, BusyKind::Other("x-custom".into()));
    let json = serde_json::to_string(&other).unwrap();
    assert_eq!(serde_json::from_str::<BusyKind>(&json).unwrap(), other);
}

#[test]
fn periods_serialise() {
    let json = serde_json::to_value(period((9, 0), (10, 0), BusyKind::Busy)).unwrap();
    assert_eq!(json["kind"], "busy");
    assert_eq!(json["span"]["start"], "2026-03-02T09:00:00Z");
}

#[test]
fn nothing_in_nothing_out() {
    assert_eq!(normalise_periods([], &range((8, 0), (18, 0))), []);
}

#[test]
fn periods_are_sorted_by_start() {
    let window = range((8, 0), (18, 0));
    let out = normalise_periods(
        [
            period((13, 0), (14, 0), BusyKind::Busy),
            period((9, 0), (10, 0), BusyKind::Busy),
        ],
        &window,
    );
    assert_eq!(
        out,
        [
            period((9, 0), (10, 0), BusyKind::Busy),
            period((13, 0), (14, 0), BusyKind::Busy)
        ]
    );
}

#[test]
fn periods_are_clipped_to_the_window_and_outsiders_dropped() {
    let window = range((9, 0), (17, 0));
    let out = normalise_periods(
        [
            period((7, 0), (10, 0), BusyKind::Busy),
            period((16, 0), (19, 0), BusyKind::Tentative),
            period((6, 0), (9, 0), BusyKind::Busy),
            period((17, 0), (18, 0), BusyKind::Busy),
        ],
        &window,
    );
    assert_eq!(
        out,
        [
            period((9, 0), (10, 0), BusyKind::Busy),
            period((16, 0), (17, 0), BusyKind::Tentative)
        ]
    );
}

#[test]
fn same_kind_overlaps_and_touching_periods_merge() {
    let window = range((8, 0), (18, 0));
    let out = normalise_periods(
        [
            period((9, 0), (10, 30), BusyKind::Busy),
            period((10, 0), (11, 0), BusyKind::Busy),
            period((11, 0), (12, 0), BusyKind::Busy),
            period((9, 30), (9, 45), BusyKind::Busy),
            period((14, 0), (15, 0), BusyKind::Busy),
        ],
        &window,
    );
    assert_eq!(
        out,
        [
            period((9, 0), (12, 0), BusyKind::Busy),
            period((14, 0), (15, 0), BusyKind::Busy)
        ]
    );
}

#[test]
fn different_kinds_over_the_same_time_are_all_kept() {
    let window = range((8, 0), (18, 0));
    let out = normalise_periods(
        [
            period((9, 0), (11, 0), BusyKind::Tentative),
            period((10, 0), (12, 0), BusyKind::Busy),
            period((9, 0), (11, 0), BusyKind::Busy),
        ],
        &window,
    );
    assert_eq!(
        out.len(),
        2,
        "the two busy periods merged, the tentative one stayed"
    );
    assert!(out.contains(&period((9, 0), (12, 0), BusyKind::Busy)));
    assert!(out.contains(&period((9, 0), (11, 0), BusyKind::Tentative)));
    assert!(out[0].span.start() <= out[1].span.start());
}

#[test]
fn a_period_inside_another_of_its_kind_is_absorbed() {
    let window = range((8, 0), (18, 0));
    let out = normalise_periods(
        [
            period((9, 0), (10, 0), BusyKind::OutOfOffice),
            period((9, 30), (9, 40), BusyKind::OutOfOffice),
        ],
        &window,
    );
    assert_eq!(out, [period((9, 0), (10, 0), BusyKind::OutOfOffice)]);
}
