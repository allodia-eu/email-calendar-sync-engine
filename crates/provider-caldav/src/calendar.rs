//! Normalizing a CalDAV calendar collection (its WebDAV properties) into the
//! engine's [`Calendar`] container.
//!
//! The collection href is the calendar's stable id (and the membership key its
//! events reference), mirroring how the JMAP adapter uses the JMAP object id. The
//! display name, description, color, **access rights** and the collection tag come from the
//! PROPFIND props; the remaining richer fields (default reminders, timezone) are left at
//! their defaults for this read slice.

use engine_core::{
    calendar::{Calendar, CalendarAccess, CalendarProvenance},
    ids::CalendarId,
    version::CollectionTag,
};

use crate::{
    dav::{DavResponse, Props},
    error::CalDavError,
};

/// Maps one calendar-collection response into a [`Calendar`].
///
/// # Errors
///
/// Returns [`CalDavError::Protocol`] if the response carries no usable href.
pub(crate) fn calendar_from_response(response: &DavResponse) -> Result<Calendar, CalDavError> {
    let href = response.href();
    let id = CalendarId::try_from(href)
        .map_err(|e| CalDavError::protocol(format!("bad calendar href {href:?}: {e}")))?;
    let name = response
        .props
        .get("displayname")
        .map_or_else(|| name_from_href(href), str::to_owned);
    let mut calendar = Calendar::new(id, name);
    calendar.description = response
        .props
        .get("calendar-description")
        .map(str::to_owned);
    calendar.color = response.props.get("calendar-color").map(str::to_owned);
    calendar.access = access_from_privileges(&response.props);
    calendar.provenance = provenance(&response.props);
    Ok(calendar)
}

/// Whose calendar this is, as far as the collection alone says (`caldav.md`, "Calendar
/// provenance"): a `CS:subscribed` collection is a feed, a `CS:shared` one a share, and one the
/// account may not write is taken for a share too, as the privileges are all a server like
/// SabreDAV says of a read-only share. The owner decides the rest, where the listing names one
/// ([`CalDavProvider::sync_calendars`](crate::CalDavProvider)): a calendar in another principal's
/// home is shared whatever the account may write there.
fn provenance(props: &Props) -> CalendarProvenance {
    if props.is_subscription() {
        CalendarProvenance::Subscribed
    } else if props.is_shared_copy() || !props.grants_member_writes() {
        CalendarProvenance::Shared
    } else {
        CalendarProvenance::Own
    }
}

/// The collection's contents marker: its `DAV:sync-token` (RFC 6578 §4), which by definition
/// is what a `sync-collection` report would answer now, or else the CalendarServer `getctag`
/// a server without the report keeps. An empty value is no marker.
pub(crate) fn collection_tag(props: &Props) -> Option<CollectionTag> {
    ["sync-token", "getctag"]
        .into_iter()
        .filter_map(|name| props.get(name))
        .find(|value| !value.is_empty())
        .map(CollectionTag::new)
}

/// Maps the server's `DAV:current-user-privilege-set` (RFC 3744 §5.4) onto the
/// engine's [`CalendarAccess`].
///
/// The privilege set answers "what may **I** do here", per authenticated principal —
/// which is why it has to be asked, not inferred: a subscribed holiday feed and a
/// colleague's read-only share are ordinary calendar collections whose only
/// distinguishing mark is the privileges they grant *this* user.
///
/// Which privileges count as a write — and why silence means "writable" — is
/// [`Props::grants_member_writes`], shared with the CardDAV address-book path.
///
/// Only `may_write` is derived. The other flags stay at the two presets: the privilege
/// set says nothing standard about whether the *collection itself* may be deleted (that
/// is `DAV:unbind` on the parent home, not on the calendar) or shared, so inventing an
/// answer from one server's spelling would be exactly the over-fit this mapping avoids.
fn access_from_privileges(props: &Props) -> CalendarAccess {
    if props.grants_member_writes() {
        CalendarAccess::owner()
    } else {
        CalendarAccess::reader()
    }
}

/// Derives a display name from the last path segment of a href, when the server
/// supplied no `displayname`.
fn name_from_href(href: &str) -> String {
    href.trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or(href)
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dav::parse_multistatus;

    /// The first calendar collection in a captured `multistatus`, mapped.
    fn mapped(xml: &str, href_suffix: &str) -> Calendar {
        let response = parse_multistatus(xml)
            .unwrap()
            .responses
            .into_iter()
            .find(|r| r.props.is_calendar() && r.href().ends_with(href_suffix))
            .expect("the collection is listed as a calendar");
        calendar_from_response(&response).unwrap()
    }

    #[test]
    fn maps_the_seed_default_calendar() {
        let calendar = mapped(
            include_str!("../tests/fixtures/calendar-home.xml"),
            "/default/",
        );
        assert_eq!(calendar.id.as_str(), "/dav/cal/alice%40test.local/default/");
        assert_eq!(calendar.name, "Stalwart Calendar (alice@test.local)");
        // Stalwart grants the owner set on Alice's own calendar.
        assert!(calendar.access.may_write);
    }

    #[test]
    fn a_share_granting_no_write_privilege_is_a_reader() {
        // Bob's calendar, shared with Alice read-only: SabreDAV grants her `read` and
        // `write-properties` (she may rename her copy) but neither `write` nor
        // `write-content`, so no event may be written into it. The old default — every
        // collection an owner — claimed she could.
        let shared = mapped(
            include_str!("../tests/fixtures/calendar-home-sabredav.xml"),
            "/bob-readonly/",
        );
        assert_eq!(shared.name, "Bob (read-only)");
        assert!(!shared.access.may_write);
        assert!(shared.access.may_read, "a reader may still read it");
        assert_eq!(shared.access, CalendarAccess::reader());
    }

    #[test]
    fn the_same_server_reports_the_users_own_calendar_as_writable() {
        // The other half of the pair: one server, one PROPFIND, two honest answers.
        let own = mapped(
            include_str!("../tests/fixtures/calendar-home-sabredav.xml"),
            "/default/",
        );
        assert!(own.access.may_write);
    }

    #[test]
    fn a_server_that_reports_no_privileges_is_taken_as_writable() {
        // Silence is not a "no": RFC 4791 §2 requires ACL support, so a server that
        // says nothing is non-conformant rather than restrictive. Hiding the edit
        // affordance there would be the worse failure; the write's `403` is the
        // backstop.
        let xml = "<D:multistatus xmlns:D=\"DAV:\" xmlns:C=\"urn:ietf:params:xml:ns:caldav\"><D:response><D:href>/dav/cal/u/work/</D:href><D:propstat><D:prop><D:resourcetype><D:collection/><C:calendar/></D:resourcetype></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>";
        let calendar = mapped(xml, "/work/");
        assert_eq!(calendar.access, CalendarAccess::owner());
    }

    #[test]
    fn a_subscription_a_share_and_a_calendar_of_ones_own_are_told_apart() {
        let listing = |resourcetype: &str, privilege: &str| {
            let xml = format!(
                "<D:multistatus xmlns:D=\"DAV:\" xmlns:C=\"urn:ietf:params:xml:ns:caldav\" \
                 xmlns:CS=\"http://calendarserver.org/ns/\"><D:response><D:href>/dav/cal/u/x/\
                 </D:href><D:propstat><D:prop><D:resourcetype><D:collection/><C:calendar/>\
                 {resourcetype}</D:resourcetype><D:current-user-privilege-set><D:privilege>\
                 <D:{privilege}/></D:privilege></D:current-user-privilege-set></D:prop>\
                 <D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>"
            );
            let response = &parse_multistatus(&xml).unwrap().responses[0];
            calendar_from_response(response).unwrap().provenance
        };
        assert_eq!(listing("", "write"), CalendarProvenance::Own);
        assert_eq!(
            listing("<CS:subscribed/>", "read"),
            CalendarProvenance::Subscribed
        );
        assert_eq!(listing("<CS:shared/>", "write"), CalendarProvenance::Shared);
        assert_eq!(listing("", "read"), CalendarProvenance::Shared);
    }

    #[test]
    fn the_sabredav_read_only_share_is_shared_and_its_own_calendar_is_own() {
        let xml = include_str!("../tests/fixtures/calendar-home-sabredav.xml");
        assert_eq!(
            mapped(xml, "/bob-readonly/").provenance,
            CalendarProvenance::Shared
        );
        assert_eq!(mapped(xml, "/default/").provenance, CalendarProvenance::Own);
    }

    #[test]
    fn falls_back_to_the_href_segment_for_a_nameless_calendar() {
        let xml = "<D:multistatus xmlns:D=\"DAV:\" xmlns:C=\"urn:ietf:params:xml:ns:caldav\"><D:response><D:href>/dav/cal/u/work/</D:href><D:propstat><D:prop><D:resourcetype><D:collection/><C:calendar/></D:resourcetype></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>";
        let response = &parse_multistatus(xml).unwrap().responses[0];
        let calendar = calendar_from_response(response).unwrap();
        assert_eq!(calendar.name, "work");
    }

    /// The tag of a listed collection whose `200` propstat carries `props`.
    fn listed_tag(props: &str) -> Option<String> {
        let xml = format!(
            "<D:multistatus xmlns:D=\"DAV:\" xmlns:C=\"urn:ietf:params:xml:ns:caldav\" xmlns:CS=\"http://calendarserver.org/ns/\"><D:response><D:href>/dav/cal/u/work/</D:href><D:propstat><D:prop><D:resourcetype><D:collection/><C:calendar/></D:resourcetype>{props}</D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>"
        );
        let response = &parse_multistatus(&xml).unwrap().responses[0];
        collection_tag(&response.props).map(|tag| tag.as_str().to_owned())
    }

    #[test]
    fn the_sync_token_is_the_collection_tag_ahead_of_the_ctag() {
        assert_eq!(
            listed_tag(
                "<D:sync-token>https://x/sync/7</D:sync-token><CS:getctag>\"22\"</CS:getctag>"
            )
            .as_deref(),
            Some("https://x/sync/7"),
        );
    }

    #[test]
    fn a_server_without_a_sync_token_is_tagged_by_its_ctag() {
        assert_eq!(
            listed_tag("<D:sync-token/><CS:getctag>\"22\"</CS:getctag>").as_deref(),
            Some("\"22\""),
        );
    }

    #[test]
    fn a_collection_with_neither_has_no_tag() {
        assert_eq!(listed_tag(""), None);
    }
}
