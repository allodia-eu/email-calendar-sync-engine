//! When a zone's offset changes: the bundled tzdb's transitions, for a writer that has to state a
//! zone's rules rather than name it (an iCalendar `VTIMEZONE`, RFC 5545 §3.6.5).
//!
//! The same tzdb the expander resolves through, so a zone written out says what the engine
//! itself reads it as.

use engine_core::time::{TimeZoneId, UtcDateTime};

use crate::{ExpandError, zone};

/// One change of a zone's offset from UTC.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ZoneTransition {
    /// The instant the new offset takes effect.
    pub at: UtcDateTime,
    /// The offset before it, in seconds east of UTC.
    pub offset_before: i32,
    /// The offset from it on, in seconds east of UTC.
    pub offset_after: i32,
    /// The abbreviation in use from it on (`CEST`, `+03`).
    pub abbreviation: String,
    /// Whether the new offset is daylight saving time.
    pub is_dst: bool,
}

/// The transitions that decide `zone`'s offset over `[from, until]`: the last one at or before
/// `from`, which sets the offset in effect there, then every one after it up to and including
/// `until`, oldest first.
///
/// A zone that never changed offset before `from` (`Etc/UTC`, a fixed `Etc/GMT-3`) has no
/// transition to set it, so the first entry is then one at `from` that keeps the offset in
/// effect there.
///
/// # Errors
///
/// [`ExpandError::UnsupportedZone`] for a zone the bundled tzdb does not hold, and
/// [`ExpandError::OutOfRange`] for an instant outside what it can represent.
pub fn zone_transitions(
    zone: &TimeZoneId,
    from: UtcDateTime,
    until: UtcDateTime,
) -> Result<Vec<ZoneTransition>, ExpandError> {
    zone::transitions(&zone::resolve_zone_id(zone)?, from, until)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> UtcDateTime {
        text.parse().unwrap()
    }

    fn amsterdam() -> TimeZoneId {
        TimeZoneId::iana("Europe/Amsterdam").unwrap()
    }

    #[test]
    fn the_first_transition_is_the_one_in_effect_at_the_start() {
        let found = zone_transitions(
            &amsterdam(),
            at("2026-06-01T00:00:00Z"),
            at("2026-12-31T00:00:00Z"),
        )
        .unwrap();
        let summary: Vec<_> = found
            .iter()
            .map(|t| {
                (
                    t.at.to_string(),
                    t.offset_before,
                    t.offset_after,
                    t.abbreviation.as_str(),
                    t.is_dst,
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                ("2026-03-29T01:00:00Z".to_owned(), 3600, 7200, "CEST", true),
                ("2026-10-25T01:00:00Z".to_owned(), 7200, 3600, "CET", false),
            ]
        );
    }

    #[test]
    fn a_transition_exactly_at_either_end_is_included() {
        let found = zone_transitions(
            &amsterdam(),
            at("2026-03-29T01:00:00Z"),
            at("2026-10-25T01:00:00Z"),
        )
        .unwrap();
        let instants: Vec<_> = found.iter().map(|t| t.at.to_string()).collect();
        assert_eq!(instants, ["2026-03-29T01:00:00Z", "2026-10-25T01:00:00Z"]);
    }

    #[test]
    fn a_zone_without_dst_has_its_last_change_and_nothing_after() {
        let found = zone_transitions(
            &TimeZoneId::iana("Asia/Tokyo").unwrap(),
            at("2026-01-01T00:00:00Z"),
            at("2030-01-01T00:00:00Z"),
        )
        .unwrap();
        assert_eq!(found.len(), 1);
        assert!(found[0].at < at("1960-01-01T00:00:00Z"));
        assert_eq!(found[0].offset_after, 9 * 3600);
    }

    #[test]
    fn a_zone_that_never_changed_keeps_its_offset_from_the_start() {
        let found = zone_transitions(
            &TimeZoneId::utc(),
            at("2026-01-01T00:00:00Z"),
            at("2027-01-01T00:00:00Z"),
        )
        .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].at, at("2026-01-01T00:00:00Z"));
        assert_eq!((found[0].offset_before, found[0].offset_after), (0, 0));
        assert!(!found[0].is_dst);
    }

    #[test]
    fn a_zone_the_tzdb_lacks_is_refused() {
        assert!(matches!(
            zone_transitions(
                &TimeZoneId::custom("tzone://Microsoft/Custom").unwrap(),
                at("2026-01-01T00:00:00Z"),
                at("2027-01-01T00:00:00Z"),
            ),
            Err(ExpandError::UnsupportedZone(_))
        ));
    }
}
