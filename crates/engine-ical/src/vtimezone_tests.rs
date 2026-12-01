use super::*;

fn at(text: &str) -> UtcDateTime {
    text.parse().unwrap()
}

fn zone(name: &str) -> TimeZoneId {
    TimeZoneId::iana(name).unwrap()
}

#[test]
fn a_zone_with_steady_rules_is_two_yearly_observances() {
    let lines = vtimezone_lines(
        &zone("Europe/Amsterdam"),
        at("2026-06-01T07:00:00Z"),
        at("2026-06-01T08:00:00Z"),
    )
    .unwrap();
    assert_eq!(
        lines,
        [
            "BEGIN:VTIMEZONE",
            "TZID:Europe/Amsterdam",
            "BEGIN:DAYLIGHT",
            "DTSTART:20260329T020000",
            "TZOFFSETFROM:+0100",
            "TZOFFSETTO:+0200",
            "RRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=-1SU",
            "TZNAME:CEST",
            "END:DAYLIGHT",
            "BEGIN:STANDARD",
            "DTSTART:20261025T030000",
            "TZOFFSETFROM:+0200",
            "TZOFFSETTO:+0100",
            "RRULE:FREQ=YEARLY;BYMONTH=10;BYDAY=-1SU",
            "TZNAME:CET",
            "END:STANDARD",
            "END:VTIMEZONE",
        ]
    );
}

#[test]
fn a_rule_by_the_nth_weekday_and_a_negative_offset() {
    let lines = vtimezone_lines(
        &zone("America/New_York"),
        at("2026-01-10T15:00:00Z"),
        at("2026-01-10T16:00:00Z"),
    )
    .unwrap();
    let text = lines.join("\n");
    assert!(
        text.contains(
            "BEGIN:STANDARD\nDTSTART:20251102T020000\nTZOFFSETFROM:-0400\nTZOFFSETTO:-0500\n\
             RRULE:FREQ=YEARLY;BYMONTH=11;BYDAY=1SU\nTZNAME:EST"
        ),
        "{text}"
    );
    assert!(
        text.contains("DTSTART:20260308T020000\nTZOFFSETFROM:-0500\nTZOFFSETTO:-0400\nRRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=2SU"),
        "{text}"
    );
}

#[test]
fn changes_before_the_rules_settled_are_listed_one_by_one() {
    // The EU moved the end of summer time from September to October in 1996, so an event from
    // 1995 needs that year's September change written out before the rules that hold since.
    let lines = vtimezone_lines(
        &zone("Europe/Amsterdam"),
        at("1995-06-01T07:00:00Z"),
        at("1995-06-01T08:00:00Z"),
    )
    .unwrap();
    let text = lines.join("\n");
    assert!(
        text.contains("DTSTART:19950326T020000\nTZOFFSETFROM:+0100\nTZOFFSETTO:+0200\nTZNAME:CEST"),
        "{text}"
    );
    assert!(
        text.contains("DTSTART:19950924T030000\nTZOFFSETFROM:+0200\nTZOFFSETTO:+0100\nTZNAME:CET"),
        "{text}"
    );
    assert!(
        text.contains("DTSTART:19961027T030000\nTZOFFSETFROM:+0200\nTZOFFSETTO:+0100\nRRULE:FREQ=YEARLY;BYMONTH=10;BYDAY=-1SU"),
        "{text}"
    );
    assert_eq!(text.matches("RRULE").count(), 2, "{text}");
}

#[test]
fn a_zone_without_daylight_saving_is_its_last_change_alone() {
    let lines = vtimezone_lines(
        &zone("Asia/Tokyo"),
        at("2026-06-01T00:00:00Z"),
        at("2026-06-01T01:00:00Z"),
    )
    .unwrap();
    let text = lines.join("\n");
    assert_eq!(text.matches("BEGIN:STANDARD").count(), 1, "{text}");
    assert!(text.contains("TZOFFSETTO:+0900"), "{text}");
    assert!(!text.contains("RRULE"), "{text}");
}

#[test]
fn an_offset_with_seconds_is_written_whole() {
    assert_eq!(offset(4772), "+011932");
    assert_eq!(offset(-18000), "-0500");
    assert_eq!(offset(0), "+0000");
}

#[test]
fn a_zone_the_tzdb_lacks_is_refused() {
    let custom = TimeZoneId::custom("tzone://Microsoft/Custom").unwrap();
    assert!(
        vtimezone_lines(
            &custom,
            at("2026-06-01T00:00:00Z"),
            at("2026-06-01T01:00:00Z")
        )
        .is_err()
    );
}

#[test]
fn weekdays_and_month_lengths() {
    let wall = |year, month, day| Wall {
        year,
        month,
        day,
        hour: 0,
        minute: 0,
        second: 0,
    };
    assert_eq!(weekday(wall(2026, 11, 30)), 1, "a Monday");
    assert_eq!(weekday(wall(2000, 2, 29)), 2, "a Tuesday");
    assert_eq!(days_in_month(2000, 2), 29);
    assert_eq!(days_in_month(2100, 2), 28);
    assert_eq!(wall(2026, 3, 29).ordinals(), [5, -1]);
    assert_eq!(wall(2026, 10, 25).ordinals(), [4, -1]);
    assert_eq!(wall(2026, 3, 8).ordinals(), [2]);
}

#[test]
fn a_zone_that_gave_up_daylight_saving_is_not_written_as_still_keeping_it() {
    // Brazil kept summer time until February 2019 and has not since.
    let lines = vtimezone_lines(
        &zone("America/Sao_Paulo"),
        at("2015-06-01T12:00:00Z"),
        at("2015-06-01T13:00:00Z"),
    )
    .unwrap();
    let text = lines.join("\n");
    assert!(!text.contains("RRULE"), "{text}");
    assert!(
        text.ends_with(
            "BEGIN:STANDARD\nDTSTART:20190217T000000\nTZOFFSETFROM:-0200\nTZOFFSETTO:-0300\n\
             TZNAME:-03\nEND:STANDARD\nEND:VTIMEZONE"
        ),
        "{text}"
    );
}
