//! Unit tests of the crate-root API.

use engine_core::time::{CalendarDate, LocalDateTime, TimeZoneId};

use super::*;

fn local(year: i32, month: u8, day: u8, hour: u8, minute: u8) -> LocalDateTime {
    LocalDateTime::new(year, month, day, hour, minute, 0).unwrap()
}

#[test]
fn utc_resolves_to_the_same_instant() {
    // UTC is `Etc/UTC`; resolving it is the identity (wall clock == instant).
    let value = CalendarDateTime::utc(local(2026, 6, 27, 22, 0));
    assert_eq!(
        resolve_instant(&value).unwrap(),
        Some("2026-06-27T22:00:00Z".parse().unwrap())
    );
}

#[test]
fn available_zones_lists_the_primary_zones_sorted() {
    let zones = available_zones();
    // Hundreds of zones — the whole bundle, far more than a host OS's ~140.
    assert!(
        zones.len() > 100,
        "expected the full tzdb, got {}",
        zones.len()
    );
    // Including cities a Windows OS zone set collapses into a single zone.
    for expected in [
        "Europe/Amsterdam",
        "Europe/Berlin",
        "America/New_York",
        "UTC",
    ] {
        assert!(
            zones.iter().any(|zone| zone == expected),
            "missing {expected}"
        );
    }
    // And no alias beside the zone it names.
    for alias in [
        "Asia/Calcutta",
        "Etc/UTC",
        "GMT",
        "US/Eastern",
        "Europe/Kiev",
    ] {
        assert!(!zones.iter().any(|zone| zone == alias), "lists {alias}");
    }
    // Sorted and de-duplicated.
    assert!(
        zones.windows(2).all(|pair| pair[0] < pair[1]),
        "not sorted/unique"
    );
    // Every offered zone is one the engine actually resolves.
    assert!(
        zones
            .iter()
            .all(|zone| is_supported_zone(&TimeZoneId::iana(zone.clone()).unwrap())),
        "an offered zone is not engine-resolvable"
    );
}

#[test]
fn primary_zone_maps_an_alias_to_its_entry_in_the_list() {
    let primary = |name: &str| {
        primary_zone(&TimeZoneId::iana(name).unwrap())
            .unwrap()
            .as_str()
            .to_owned()
    };
    assert_eq!(primary("Asia/Calcutta"), "Asia/Kolkata");
    assert_eq!(primary("Etc/UTC"), "UTC");
    assert_eq!(primary("US/Eastern"), "America/New_York");
    assert_eq!(primary("Europe/Kiev"), "Europe/Kyiv");
    // A primary answers itself, and a case-insensitive match its own spelling.
    assert_eq!(primary("Europe/Amsterdam"), "Europe/Amsterdam");
    assert_eq!(primary("europe/amsterdam"), "Europe/Amsterdam");
    // Every bundled name, alias or not, lands on an entry the picker lists.
    let zones = available_zones();
    for name in jiff_tzdb::available() {
        let entry = primary(name);
        assert!(zones.contains(&entry), "{name} maps to unlisted {entry}");
    }
}

#[test]
fn an_alias_resolves_to_the_same_instant_as_its_primary() {
    let at = |zone: &str| {
        let value = CalendarDateTime::Zoned {
            local: local(2026, 6, 27, 22, 0),
            zone: TimeZoneId::iana(zone).unwrap(),
        };
        resolve_instant(&value).unwrap()
    };
    assert_eq!(at("Asia/Calcutta"), at("Asia/Kolkata"));
    assert_eq!(at("US/Eastern"), at("America/New_York"));
}

#[test]
fn primary_zone_refuses_a_zone_the_bundle_cannot_resolve() {
    for zone in [
        TimeZoneId::custom("Custom/Zone").unwrap(),
        TimeZoneId::iana("Nowhere/Atlantis").unwrap(),
    ] {
        assert!(matches!(
            primary_zone(&zone),
            Err(ExpandError::UnsupportedZone(_))
        ));
    }
}

#[test]
fn a_named_zone_resolves_through_tzdata() {
    // The user's real bug: an Amsterdam 22:00 event in summer (CEST, UTC+2)
    // is the instant 20:00Z — so a host localizes it correctly anywhere, not
    // just for a device that happens to share the authoring zone.
    let value = CalendarDateTime::Zoned {
        local: local(2026, 6, 27, 22, 0),
        zone: TimeZoneId::iana("Europe/Amsterdam").unwrap(),
    };
    assert_eq!(
        resolve_instant(&value).unwrap(),
        Some("2026-06-27T20:00:00Z".parse().unwrap())
    );
    // The same wall clock in winter (CET, UTC+1) is a different instant.
    let winter = CalendarDateTime::Zoned {
        local: local(2026, 1, 27, 22, 0),
        zone: TimeZoneId::iana("Europe/Amsterdam").unwrap(),
    };
    assert_eq!(
        resolve_instant(&winter).unwrap(),
        Some("2026-01-27T21:00:00Z".parse().unwrap())
    );
}

#[test]
fn floating_and_all_day_have_no_instant() {
    // No zone → no fixed instant; the host renders these as wall-clock/date.
    let floating = CalendarDateTime::Floating(local(2026, 6, 27, 9, 0));
    assert_eq!(resolve_instant(&floating).unwrap(), None);
    let all_day = CalendarDateTime::Date(CalendarDate::new(2026, 6, 27).unwrap());
    assert_eq!(resolve_instant(&all_day).unwrap(), None);
}

#[test]
fn a_custom_zone_is_unsupported() {
    // A custom/embedded VTIMEZONE cannot be resolved from the bundled tzdb.
    let value = CalendarDateTime::Zoned {
        local: local(2026, 6, 27, 22, 0),
        zone: TimeZoneId::custom("/example.com/Custom").unwrap(),
    };
    assert!(matches!(
        resolve_instant(&value),
        Err(ExpandError::UnsupportedZone(_))
    ));
}

#[test]
fn resolve_instant_in_resolves_floating_through_the_host_zone() {
    // A floating wall-clock has no zone, so it resolves through the display zone:
    // 09:00 in Amsterdam (summer, UTC+2) is 07:00Z.
    let floating = CalendarDateTime::Floating(local(2026, 6, 27, 9, 0));
    let ams = TimeZoneId::iana("Europe/Amsterdam").unwrap();
    assert_eq!(
        resolve_instant_in(&floating, &ams).unwrap(),
        "2026-06-27T07:00:00Z".parse().unwrap()
    );
    // The same floating time resolves differently under a different host zone
    // (New York summer, UTC-4): 09:00 -> 13:00Z.
    let ny = TimeZoneId::iana("America/New_York").unwrap();
    assert_eq!(
        resolve_instant_in(&floating, &ny).unwrap(),
        "2026-06-27T13:00:00Z".parse().unwrap()
    );
}

#[test]
fn resolve_instant_in_uses_an_all_day_value_at_host_zone_midnight() {
    // An all-day value sorts at the start of its day in the display zone:
    // 2026-06-27 midnight in Amsterdam (summer, UTC+2) is 2026-06-26T22:00Z.
    let all_day = CalendarDateTime::Date(CalendarDate::new(2026, 6, 27).unwrap());
    let ams = TimeZoneId::iana("Europe/Amsterdam").unwrap();
    assert_eq!(
        resolve_instant_in(&all_day, &ams).unwrap(),
        "2026-06-26T22:00:00Z".parse().unwrap()
    );
}

#[test]
fn resolve_instant_in_keeps_a_zoned_value_in_its_own_zone() {
    // A zoned value ignores the host zone — its own zone wins. Amsterdam 22:00
    // is 20:00Z whether the host zone is New York or anything else.
    let zoned = CalendarDateTime::Zoned {
        local: local(2026, 6, 27, 22, 0),
        zone: TimeZoneId::iana("Europe/Amsterdam").unwrap(),
    };
    let ny = TimeZoneId::iana("America/New_York").unwrap();
    assert_eq!(
        resolve_instant_in(&zoned, &ny).unwrap(),
        "2026-06-27T20:00:00Z".parse().unwrap()
    );
}

#[test]
fn supported_zone_accepts_iana_and_rejects_custom_or_unknown() {
    assert!(is_supported_zone(&TimeZoneId::utc()));
    assert!(is_supported_zone(
        &TimeZoneId::iana("Europe/Amsterdam").unwrap()
    ));
    // A syntactically-valid IANA name absent from the bundle is not supported.
    assert!(!is_supported_zone(
        &TimeZoneId::iana("Mars/Olympus").unwrap()
    ));
    // A custom/embedded VTIMEZONE is never resolvable here.
    assert!(!is_supported_zone(
        &TimeZoneId::custom("/example.com/Custom").unwrap()
    ));
}
