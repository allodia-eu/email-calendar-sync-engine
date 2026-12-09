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
    let raw = build_free_busy_request(&organiser, &query, "4FD3AD926350", at(7, 12, 30)).unwrap();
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

fn plain_query() -> FreeBusyQuery {
    FreeBusyQuery::new(span((8, 0, 0), (9, 0, 0)), [who("bob")]).unwrap()
}

#[test]
fn a_hostile_uid_cannot_inject_a_line() {
    let organiser = SchedulingIdentity::new(who("alice"));
    let raw = build_free_busy_request(
        &organiser,
        &plain_query(),
        "x\r\nATTENDEE:mailto:evil@example.com",
        at(7, 0, 0),
    )
    .unwrap();
    assert!(!raw.as_str().contains("\r\nATTENDEE:mailto:evil"));
}

#[test]
fn an_empty_uid_is_refused() {
    let organiser = SchedulingIdentity::new(who("alice"));
    for uid in ["", "\r\n"] {
        assert!(build_free_busy_request(&organiser, &plain_query(), uid, at(7, 0, 0)).is_err());
    }
}

#[test]
fn control_characters_in_an_address_cannot_inject_a_line() {
    let hostile = CalendarAddress::parse("bob\r\nATTENDEE:mailto:evil@example.com").unwrap();
    let query = FreeBusyQuery::new(span((8, 0, 0), (9, 0, 0)), [hostile.clone()]).unwrap();
    let organiser = SchedulingIdentity::new(hostile);
    let text = build_free_busy_request(&organiser, &query, "u", at(7, 0, 0))
        .unwrap()
        .as_str()
        .to_owned();
    assert!(
        text.lines()
            .all(|line| !line.starts_with("ATTENDEE:mailto:evil"))
    );
    assert_eq!(text.lines().count(), 13, "no line was added");
}

#[test]
fn the_request_uses_the_prodid_every_document_here_does() {
    assert!(request().contains(&format!("PRODID:{}\r\n", crate::export::PRODID)));
}

fn reply(freebusy: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REPLY\r\nBEGIN:VFREEBUSY\r\n\
         DTSTART:19970308T000000Z\r\nDTEND:19970310T000000Z\r\n\
         ATTENDEE:mailto:bob@example.com\r\n{freebusy}\r\nEND:VFREEBUSY\r\nEND:VCALENDAR\r\n"
    )
}

fn only(text: &str) -> FreeBusyReply {
    let mut replies = parse_free_busy_reply(text).unwrap();
    assert_eq!(replies.len(), 1);
    replies.remove(0)
}

fn busy(from: (u8, u8, u8), to: (u8, u8, u8), kind: BusyKind) -> BusyPeriod {
    BusyPeriod::new(span(from, to), kind)
}

#[test]
fn the_request_reads_back_as_a_reply_shape_with_its_window() {
    let parsed = only(&request().replace("METHOD:REQUEST", "METHOD:REPLY"));
    assert_eq!(parsed.window, span((8, 0, 0), (10, 0, 0)));
    assert_eq!(parsed.attendee, Some(who("bob")));
    assert_eq!(parsed.periods, []);
}

#[test]
fn rfc_5545_examples_read_in_both_period_forms() {
    // RFC 5545 section 3.8.2.6.
    let parsed = only(&reply(
        "FREEBUSY;FBTYPE=BUSY-UNAVAILABLE:19970308T160000Z/PT8H30M\r\n\
         FREEBUSY;FBTYPE=BUSY:19970308T160000Z/PT3H,19970308T200000Z/PT1H,\
         19970308T230000Z/19970309T000000Z",
    ));
    assert_eq!(
        parsed.periods,
        [
            busy((8, 16, 0), (9, 0, 30), BusyKind::Unavailable),
            busy((8, 16, 0), (8, 19, 0), BusyKind::Busy),
            busy((8, 20, 0), (8, 21, 0), BusyKind::Busy),
            busy((8, 23, 0), (9, 0, 0), BusyKind::Busy),
        ]
    );
}

#[test]
fn fbtype_defaults_to_busy_and_names_every_strength() {
    let parsed = only(&reply(
        "FREEBUSY:19970308T100000Z/19970308T110000Z\r\n\
         FREEBUSY;FBTYPE=busy-tentative:19970308T120000Z/19970308T130000Z\r\n\
         FREEBUSY;FBTYPE=BUSY-UNAVAILABLE:19970308T140000Z/19970308T150000Z",
    ));
    let kinds: Vec<_> = parsed.periods.iter().map(|p| p.kind.clone()).collect();
    assert_eq!(
        kinds,
        [BusyKind::Busy, BusyKind::Tentative, BusyKind::Unavailable]
    );
}

#[test]
fn free_periods_are_not_busy_and_unknown_types_are_busy() {
    let parsed = only(&reply(
        "FREEBUSY;FBTYPE=FREE:19970308T100000Z/19970308T110000Z\r\n\
         FREEBUSY;FBTYPE=X-SOMETHING:19970308T120000Z/19970308T130000Z",
    ));
    assert_eq!(
        parsed.periods,
        [busy((8, 12, 0), (8, 13, 0), BusyKind::Busy)]
    );
}

#[test]
fn garbage_inside_a_free_line_is_ignored() {
    let parsed = only(&reply("FREEBUSY;FBTYPE=FREE:nonsense,19970308T100000/PXYZ"));
    assert_eq!(parsed.periods, []);
}

#[test]
fn an_unreadable_busy_period_fails_the_reply_rather_than_reading_as_free() {
    for bad in [
        "FREEBUSY:nonsense",
        "FREEBUSY:19970308T100000Z",
        "FREEBUSY:19970308T110000Z/19970308T100000Z",
        "FREEBUSY:19970308T100000/19970308T110000",
        "FREEBUSY:19970308T100000Z/PXYZ",
        "FREEBUSY:19970308T100000Z/-PT1H",
        "FREEBUSY;TZID=Europe/Amsterdam:19970308T100000/19970308T110000",
        "FREEBUSY;TZID=Europe/Amsterdam:19970308T100000Z/19970308T110000Z",
        "FREEBUSY:19970308T100000Z/19970308T110000Z,garbage",
        "FREEBUSY:19970308T100000Z/19970308T110000Z,",
        "FREEBUSY:",
    ] {
        assert!(parse_free_busy_reply(&reply(bad)).is_err(), "{bad}");
    }
}

#[test]
fn a_zero_length_period_covers_no_time_and_is_dropped() {
    let parsed = only(&reply(
        "FREEBUSY:19970308T100000Z/19970308T100000Z,19970308T110000Z/PT0S,19970308T120000Z/PT1H",
    ));
    assert_eq!(
        parsed.periods,
        [busy((8, 12, 0), (8, 13, 0), BusyKind::Busy)]
    );
}

#[test]
fn the_window_is_mandatory_utc_and_forward() {
    let wrap = |head: &str| {
        format!(
            "BEGIN:VCALENDAR\r\nBEGIN:VFREEBUSY\r\n{head}FREEBUSY:19970308T100000Z/19970308T110000Z\r\nEND:VFREEBUSY\r\nEND:VCALENDAR\r\n"
        )
    };
    assert!(
        parse_free_busy_reply(&wrap(
            "DTSTART:19970308T000000Z\r\nDTEND:19970310T000000Z\r\n"
        ))
        .is_ok()
    );
    for head in [
        "",
        "DTSTART:19970308T000000Z\r\n",
        "DTEND:19970310T000000Z\r\n",
        "DTSTART:19970308T000000\r\nDTEND:19970310T000000\r\n",
        "DTSTART;TZID=Europe/Amsterdam:19970308T000000\r\nDTEND;TZID=Europe/Amsterdam:19970310T000000\r\n",
        "DTSTART:19970310T000000Z\r\nDTEND:19970308T000000Z\r\n",
        "DTSTART:19970308T000000Z\r\nDTEND:19970308T000000Z\r\n",
    ] {
        assert!(parse_free_busy_reply(&wrap(head)).is_err(), "{head}");
    }
}

#[test]
fn a_reply_with_no_vfreebusy_is_an_error() {
    let err =
        parse_free_busy_reply("BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n")
            .unwrap_err();
    assert!(err.detail().contains("VFREEBUSY"));
}

#[test]
fn a_folded_freebusy_line_is_unfolded() {
    let parsed = only(&reply(
        "FREEBUSY;FBTYPE=BUSY:19970308T100000Z/19970308T110000Z,\r\n 19970308T120000Z/19970308T130000Z",
    ));
    assert_eq!(parsed.periods.len(), 2);
}

#[test]
fn each_vfreebusy_is_its_own_reply_with_its_own_attendee_and_window() {
    let text = "BEGIN:VCALENDAR\r\n\
        BEGIN:VFREEBUSY\r\nDTSTART:19970308T000000Z\r\nDTEND:19970309T000000Z\r\n\
        ATTENDEE;CN=Bob:mailto:Bob@example.com\r\n\
        FREEBUSY:19970308T100000Z/19970308T110000Z\r\nEND:VFREEBUSY\r\n\
        BEGIN:VFREEBUSY\r\nDTSTART:19970308T000000Z\r\nDTEND:19970308T120000Z\r\n\
        FREEBUSY:19970308T100000Z/19970308T110000Z\r\nEND:VFREEBUSY\r\n\
        END:VCALENDAR\r\n";
    let replies = parse_free_busy_reply(text).unwrap();
    assert_eq!(replies.len(), 2);
    assert_eq!(
        replies[0].attendee.as_ref().map(CalendarAddress::as_str),
        Some("Bob@example.com"),
        "the spelling is the server's; matching is the caller's"
    );
    assert_eq!(replies[0].window, span((8, 0, 0), (9, 0, 0)));
    assert_eq!(replies[1].attendee, None);
    assert_eq!(replies[1].window, span((8, 0, 0), (8, 12, 0)));
}

#[test]
fn an_unreadable_attendee_fails_the_reply() {
    let text = reply("FREEBUSY:19970308T100000Z/19970308T110000Z")
        .replace("mailto:bob@example.com", "mailto:not-an-address");
    assert!(parse_free_busy_reply(&text).is_err());
}
