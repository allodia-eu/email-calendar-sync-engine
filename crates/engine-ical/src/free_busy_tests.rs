use engine_core::{
    calendar::{BusyKind, BusyPeriod, UtcRange},
    time::UtcDateTime,
};
use engine_provider::{CalendarAddress, FreeBusyQuery, SchedulingIdentity};

use super::*;

fn at(day: u8, hour: u8, minute: u8) -> UtcDateTime {
    UtcDateTime::new(1997, 3, day, hour, minute, 0).unwrap()
}

fn span(from: (u8, u8, u8), to: (u8, u8, u8)) -> UtcRange {
    UtcRange::new(at(from.0, from.1, from.2), at(to.0, to.1, to.2)).unwrap()
}

fn who(local: &str) -> CalendarAddress {
    CalendarAddress::parse(&format!("{local}@example.com")).unwrap()
}

fn request() -> String {
    let query = FreeBusyQuery::new(
        span((8, 0, 0), (10, 0, 0)),
        [who("bob"), who("eric"), who("bob")],
    )
    .unwrap();
    let organiser = SchedulingIdentity::named(who("alice"), "Alice, the \"Organiser\"");
    let raw = build_free_busy_request(&organiser, &query, "4FD3AD926350", at(7, 12, 30));
    raw.as_str().to_owned()
}

#[test]
fn the_request_is_a_vfreebusy_with_method_request() {
    let text = request();
    let expected = [
        "BEGIN:VCALENDAR",
        "VERSION:2.0",
        "PRODID:-//PIM Sync Engine//EN",
        "METHOD:REQUEST",
        "BEGIN:VFREEBUSY",
        "UID:4FD3AD926350",
        "DTSTAMP:19970307T123000Z",
        "DTSTART:19970308T000000Z",
        "DTEND:19970310T000000Z",
    ];
    let lines: Vec<&str> = text.split("\r\n").collect();
    assert_eq!(&lines[..expected.len()], expected);
}

#[test]
fn the_request_names_the_organiser_and_each_address_once_in_order() {
    let text = request();
    let lines: Vec<&str> = text.split("\r\n").collect();
    assert_eq!(
        lines[9],
        "ORGANIZER;CN=\"Alice, the ^'Organiser^'\":mailto:alice@example.com"
    );
    assert_eq!(lines[10], "ATTENDEE:mailto:bob@example.com");
    assert_eq!(lines[11], "ATTENDEE:mailto:eric@example.com");
    assert_eq!(&lines[12..], ["END:VFREEBUSY", "END:VCALENDAR", ""]);
}

#[test]
fn a_hostile_uid_cannot_inject_a_line() {
    let query = FreeBusyQuery::new(span((8, 0, 0), (9, 0, 0)), [who("bob")]).unwrap();
    let organiser = SchedulingIdentity::new(who("alice"));
    let raw = build_free_busy_request(
        &organiser,
        &query,
        "x\r\nATTENDEE:mailto:evil@example.com",
        at(7, 0, 0),
    );
    assert!(!raw.as_str().contains("\r\nATTENDEE:mailto:evil"));
}

#[test]
fn the_request_reads_back_as_a_vfreebusy() {
    let reply = parse_free_busy_reply(&request()).unwrap();
    assert_eq!(reply.window, Some(span((8, 0, 0), (10, 0, 0))));
    assert_eq!(reply.periods, []);
}

fn reply(freebusy: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REPLY\r\nBEGIN:VFREEBUSY\r\n\
         DTSTART:19970308T000000Z\r\nDTEND:19970310T000000Z\r\n\
         ATTENDEE:mailto:bob@example.com\r\n{freebusy}\r\nEND:VFREEBUSY\r\nEND:VCALENDAR\r\n"
    )
}

fn busy(from: (u8, u8, u8), to: (u8, u8, u8), kind: BusyKind) -> BusyPeriod {
    BusyPeriod::new(span(from, to), kind)
}

#[test]
fn rfc_5545_examples_read_in_both_period_forms() {
    // RFC 5545 section 3.8.2.6.
    let parsed = parse_free_busy_reply(&reply(
        "FREEBUSY;FBTYPE=BUSY-UNAVAILABLE:19970308T160000Z/PT8H30M\r\n\
         FREEBUSY;FBTYPE=BUSY:19970308T160000Z/PT3H,19970308T200000Z/PT1H,\
         19970308T230000Z/19970309T000000Z",
    ))
    .unwrap();
    assert_eq!(
        parsed.periods,
        [
            busy((8, 16, 0), (9, 0, 30), BusyKind::Unavailable),
            busy((8, 16, 0), (8, 19, 0), BusyKind::Busy),
            busy((8, 20, 0), (8, 21, 0), BusyKind::Busy),
            busy((8, 23, 0), (9, 0, 0), BusyKind::Busy),
        ]
    );
    assert_eq!(parsed.window, Some(span((8, 0, 0), (10, 0, 0))));
}

#[test]
fn fbtype_defaults_to_busy_and_names_every_strength() {
    let parsed = parse_free_busy_reply(&reply(
        "FREEBUSY:19970308T100000Z/19970308T110000Z\r\n\
         FREEBUSY;FBTYPE=busy-tentative:19970308T120000Z/19970308T130000Z\r\n\
         FREEBUSY;FBTYPE=BUSY-UNAVAILABLE:19970308T140000Z/19970308T150000Z",
    ))
    .unwrap();
    let kinds: Vec<_> = parsed.periods.iter().map(|p| p.kind.clone()).collect();
    assert_eq!(
        kinds,
        [BusyKind::Busy, BusyKind::Tentative, BusyKind::Unavailable]
    );
}

#[test]
fn free_periods_are_not_busy_and_unknown_types_are_busy() {
    let parsed = parse_free_busy_reply(&reply(
        "FREEBUSY;FBTYPE=FREE:19970308T100000Z/19970308T110000Z\r\n\
         FREEBUSY;FBTYPE=X-SOMETHING:19970308T120000Z/19970308T130000Z",
    ))
    .unwrap();
    assert_eq!(
        parsed.periods,
        [busy((8, 12, 0), (8, 13, 0), BusyKind::Busy)]
    );
}

#[test]
fn malformed_periods_are_skipped_and_the_rest_kept() {
    let parsed = parse_free_busy_reply(&reply(
        "FREEBUSY:nonsense,19970308T100000Z,19970308T110000Z/19970308T100000Z,\
         19970308T100000Z/19970308T100000Z,19970308T100000/19970308T110000Z,\
         19970308T100000Z/PXYZ,19970308T100000Z/-PT1H,19970308T150000Z/19970308T160000Z",
    ))
    .unwrap();
    assert_eq!(
        parsed.periods,
        [busy((8, 15, 0), (8, 16, 0), BusyKind::Busy)]
    );
}

#[test]
fn a_reply_with_no_vfreebusy_is_an_error() {
    let err =
        parse_free_busy_reply("BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n")
            .unwrap_err();
    assert!(err.detail().contains("VFREEBUSY"));
}

#[test]
fn a_reply_without_a_window_leaves_it_to_the_request() {
    let parsed = parse_free_busy_reply(
        "BEGIN:VCALENDAR\r\nBEGIN:VFREEBUSY\r\nDTSTART:19970308T000000\r\n\
         FREEBUSY:19970308T100000Z/19970308T110000Z\r\nEND:VFREEBUSY\r\nEND:VCALENDAR\r\n",
    )
    .unwrap();
    assert_eq!(parsed.window, None);
    assert_eq!(parsed.periods.len(), 1);
}

#[test]
fn a_folded_freebusy_line_is_unfolded() {
    let parsed = parse_free_busy_reply(&reply(
        "FREEBUSY;FBTYPE=BUSY:19970308T100000Z/19970308T110000Z,\r\n 19970308T120000Z/19970308T130000Z",
    ))
    .unwrap();
    assert_eq!(parsed.periods.len(), 2);
}

#[test]
fn several_vfreebusy_components_pool_their_periods() {
    let text = "BEGIN:VCALENDAR\r\nBEGIN:VFREEBUSY\r\n\
        FREEBUSY:19970308T100000Z/19970308T110000Z\r\nEND:VFREEBUSY\r\n\
        BEGIN:VFREEBUSY\r\nFREEBUSY:19970308T120000Z/19970308T130000Z\r\nEND:VFREEBUSY\r\n\
        END:VCALENDAR\r\n";
    assert_eq!(parse_free_busy_reply(text).unwrap().periods.len(), 2);
}
