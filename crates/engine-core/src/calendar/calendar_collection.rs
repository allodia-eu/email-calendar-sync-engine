//! Calendar collections.

use serde::{Deserialize, Serialize};

use super::{Alert, ConferenceService};
use crate::{
    extended::ExtendedProperties, ids::CalendarId, time::TimeZoneId, version::RevisionTokens,
};

/// The caller's normalized access rights on a calendar.
///
/// Normalizes JMAP `CalendarRights` (RFC 8984 / JMAP Calendars draft), Google
/// `accessRole` (owner/writer/reader/freeBusyReader), and CalDAV privileges onto
/// a small set of booleans. A free-busy-only calendar is visible only for
/// availability, not its events.
// The fields are independent permission flags mirroring the provider rights
// model (JMAP `CalendarRights` is likewise a set of booleans), not a state that
// an enum would express better.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarAccess {
    /// May read the calendar's events.
    pub may_read: bool,
    /// May create, update, and delete events.
    pub may_write: bool,
    /// May share the calendar with others.
    pub may_share: bool,
    /// May delete the calendar itself.
    pub may_delete: bool,
    /// May respond to invitations (RSVP).
    pub may_rsvp: bool,
    /// May read free/busy availability.
    pub may_read_free_busy: bool,
}

impl CalendarAccess {
    /// Full access, as the owner.
    #[must_use]
    pub fn owner() -> Self {
        Self {
            may_read: true,
            may_write: true,
            may_share: true,
            may_delete: true,
            may_rsvp: true,
            may_read_free_busy: true,
        }
    }

    /// Read and RSVP, but not write/share/delete.
    #[must_use]
    pub fn reader() -> Self {
        Self {
            may_read: true,
            may_write: false,
            may_share: false,
            may_delete: false,
            may_rsvp: true,
            may_read_free_busy: true,
        }
    }

    /// Free/busy availability only; events are not readable.
    #[must_use]
    pub fn free_busy_only() -> Self {
        Self {
            may_read: false,
            may_write: false,
            may_share: false,
            may_delete: false,
            may_rsvp: false,
            may_read_free_busy: true,
        }
    }
}

impl Default for CalendarAccess {
    fn default() -> Self {
        Self::owner()
    }
}

open_enum! {
    /// Whose calendar this is to the account, and how it got there: what a host decides
    /// whether to offer a calendar for editing, sharing or removal from, and what a migration
    /// decides whether to copy. Each adapter fills it from what its server says
    /// (`calendar-semantics.md`, "Calendar provenance"); [`Calendar::access`] is a separate
    /// answer, what the account may do.
    #[derive(Default)]
    CalendarProvenance {
        /// The account's own: it made the calendar, or the server made it for the account as
        /// its default.
        #[default]
        Own => "own",
        /// Another account's calendar, shared with this one.
        Shared => "shared",
        /// A read-only feed the account subscribed to (an ICS URL), kept up to date by the
        /// server.
        Subscribed => "subscribed",
        /// Made and kept by the service itself (holidays, birthdays), not by anyone.
        Generated => "generated",
    }
}

/// A calendar collection (JSCalendar/JMAP `Calendar`, CalDAV calendar
/// collection, Google `calendarList` entry).
///
/// A calendar carries access rights, subscription/visibility, owner, default
/// reminders, timezone, and color — not only event membership (`modeling.md`).
/// Default reminders are split into timed and all-day sets, as JMAP requires.
///
/// Built with [`Calendar::new`] and the fields set on it: the type is `non_exhaustive`, so a
/// field added later does not break a host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Calendar {
    /// The collection's stable id.
    pub id: CalendarId,
    /// The display name.
    pub name: String,
    /// A free-text description.
    pub description: Option<String>,
    /// A display color (CSS color name or `#hex`).
    pub color: Option<String>,
    /// A provider-supplied sort hint; lower sorts first.
    pub sort_order: u32,
    /// Whether the user is subscribed to (wants to see) this calendar.
    pub is_subscribed: bool,
    /// Whether the calendar is currently shown, or `None` where the provider does not say (Graph,
    /// CalDAV). Read from JMAP `isVisible` and Google `selected` and `hidden`
    /// (`calendar-semantics.md`, "A calendar's visibility").
    pub is_visible: Option<bool>,
    /// Whether this is the default calendar for new events.
    pub is_default: bool,
    /// The owner's address, if shared with the user by someone.
    pub owner: Option<String>,
    /// Whose calendar this is to the account. A calendar stored before it was read is
    /// [`Own`](CalendarProvenance::Own) until the next sync.
    #[serde(default)]
    pub provenance: CalendarProvenance,
    /// The calendar's default timezone, used to resolve floating/all-day values.
    pub time_zone: Option<TimeZoneId>,
    /// Default alerts inherited by timed events that opt in.
    pub default_alerts_with_time: Vec<Alert>,
    /// Default alerts inherited by all-day events that opt in.
    pub default_alerts_without_time: Vec<Alert>,
    /// The caller's access rights.
    pub access: CalendarAccess,
    /// The services whose meetings this calendar's server makes itself when an event asks for
    /// one (Teams on an Exchange calendar, Meet on a Google one), in the server's order; empty
    /// where it makes none (`calendar-semantics.md`, "Conferences"). A retired service a
    /// server still names is left out. It is the server's answer whatever [`Self::access`]
    /// says, so a calendar the caller cannot write may still list one.
    #[serde(default)]
    pub native_conferences: Vec<ConferenceService>,
    /// Per-object revision tokens, if the provider supplies any.
    pub revisions: RevisionTokens,
    /// Preserved provider-defined extended properties.
    pub extended: ExtendedProperties,
}

impl Calendar {
    /// Creates an owned, subscribed, visible calendar with the given id and name.
    #[must_use]
    pub fn new(id: CalendarId, name: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            description: None,
            color: None,
            sort_order: 0,
            is_subscribed: true,
            is_visible: None,
            is_default: false,
            owner: None,
            provenance: CalendarProvenance::Own,
            time_zone: None,
            default_alerts_with_time: Vec::new(),
            default_alerts_without_time: Vec::new(),
            access: CalendarAccess::owner(),
            native_conferences: Vec::new(),
            revisions: RevisionTokens::none(),
            extended: ExtendedProperties::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id() -> CalendarId {
        CalendarId::try_from("cal-1").unwrap()
    }

    #[test]
    fn new_calendar_is_owned_and_visible() {
        let cal = Calendar::new(id(), "Work");
        assert!(cal.access.may_write);
        assert!(cal.is_subscribed);
        assert_eq!(cal.is_visible, None);
        assert!(!cal.is_default);
    }

    #[test]
    fn provenance_is_an_open_set_and_a_stored_calendar_without_one_is_own() {
        let mut cal = Calendar::new(id(), "Feed");
        assert_eq!(cal.provenance, CalendarProvenance::Own);
        cal.provenance = CalendarProvenance::Subscribed;
        let json = serde_json::to_value(&cal).unwrap();
        assert_eq!(json["provenance"], "subscribed");
        assert_eq!(
            serde_json::from_value::<Calendar>(json.clone()).unwrap(),
            cal
        );
        let mut stored = json;
        stored.as_object_mut().unwrap().remove("provenance");
        let read: Calendar = serde_json::from_value(stored).unwrap();
        assert_eq!(read.provenance, CalendarProvenance::Own);
        assert_eq!(
            CalendarProvenance::from_wire("delegated"),
            CalendarProvenance::Other("delegated".into())
        );
    }

    #[test]
    fn access_levels_differ() {
        assert!(!CalendarAccess::reader().may_write);
        assert!(CalendarAccess::reader().may_rsvp);
        assert!(!CalendarAccess::free_busy_only().may_read);
        assert!(CalendarAccess::free_busy_only().may_read_free_busy);
    }

    #[test]
    fn roundtrips_through_json() {
        let mut cal = Calendar::new(id(), "Shared");
        cal.access = CalendarAccess::reader();
        cal.owner = Some("boss@example.com".into());
        cal.time_zone = Some(TimeZoneId::iana("Europe/Amsterdam").unwrap());
        cal.native_conferences = vec![ConferenceService::Teams];
        let json = serde_json::to_string(&cal).unwrap();
        assert_eq!(serde_json::from_str::<Calendar>(&json).unwrap(), cal);
    }

    #[test]
    fn a_calendar_stored_before_native_conferences_reads_with_none() {
        let mut stored = serde_json::to_value(Calendar::new(id(), "Work")).unwrap();
        stored.as_object_mut().unwrap().remove("native_conferences");
        let cal: Calendar = serde_json::from_value(stored).unwrap();
        assert_eq!(cal.native_conferences, []);
    }
}
