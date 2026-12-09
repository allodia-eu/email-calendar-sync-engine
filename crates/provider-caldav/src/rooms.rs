//! Listing the rooms an account can book: a `DAV:principal-property-search` on
//! `calendar-user-type` = `ROOM` (RFC 6638 §2.4.2, RFC 3744 §9.4), asked of each principal
//! collection that offers the search.
//!
//! Whether a collection offers it is read once from its `principal-search-property-set`
//! (RFC 3744 §9.5): Nextcloud offers only `displayname` and `email-address`, and answers a search
//! on `calendar-user-type` with an empty listing, so a server that does not offer the property is
//! not asked. A server that offers it nowhere (or whose principal names no collection, or
//! refuses the question with `403` or `404`) lists no rooms: [`Provider::rooms`] still answers
//! `Some` (the account can ask), and the list is empty with [`NotListed`](RoomCoverage::NotListed).
//! Where it is offered the list is [`VisibleOnly`](RoomCoverage::VisibleOnly): a search lists the
//! principals the account may read, which is not the server's whole directory.
//!
//! [`Provider::rooms`]: engine_provider::Provider::rooms

use async_trait::async_trait;
use engine_core::ids::AccountId;
use engine_provider::{
    CalendarAddress, CalendarUserAddresses, ProviderResult, Room, RoomCoverage, RoomList, Rooms,
};
use quick_xml::{Reader, events::Event};

use crate::{
    dav::escape_stray_ampersands,
    discovery::follow,
    error::CalDavError,
    provider::CalDavProvider,
    target::Target,
    transport::{DavExecutor, DavMethod},
};

/// The principal collections of the user's principal (RFC 3744 §5.8).
const COLLECTIONS: &str = concat!(
    r#"<?xml version="1.0" encoding="utf-8"?>"#,
    r#"<d:propfind xmlns:d="DAV:"><d:prop><d:principal-collection-set/></d:prop></d:propfind>"#,
);

/// The properties a collection can be searched on (RFC 3744 §9.5).
const SEARCHABLE: &str = concat!(
    r#"<?xml version="1.0" encoding="utf-8"?>"#,
    r#"<d:principal-search-property-set xmlns:d="DAV:"/>"#,
);

/// The principals whose `calendar-user-type` is `ROOM`, with what lists a room.
const ROOM_SEARCH: &str = concat!(
    r#"<?xml version="1.0" encoding="utf-8"?>"#,
    r#"<d:principal-property-search xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">"#,
    r#"<d:property-search><d:prop><c:calendar-user-type/></d:prop><d:match>ROOM</d:match>"#,
    r#"</d:property-search>"#,
    r#"<d:prop><d:displayname/><c:calendar-user-type/><c:calendar-user-address-set/></d:prop>"#,
    r#"</d:principal-property-search>"#,
);

#[async_trait]
impl Rooms for CalDavProvider {
    async fn list_rooms(&self, _account: &AccountId) -> ProviderResult<RoomList> {
        let collections = self
            .scheduling
            .room_collections
            .get_or_try_init(|| searchable_collections(self.executor(), self.principal.as_deref()))
            .await?;
        let mut rooms: Vec<Room> = Vec::new();
        for collection in collections {
            let found = self
                .executor()
                .send(
                    DavMethod::Report,
                    Target::Issued(collection),
                    "0",
                    ROOM_SEARCH.to_owned(),
                )
                .await?
                .into_multistatus()?;
            for response in &found.responses {
                let props = &response.props;
                if props
                    .get("calendar-user-type")
                    .is_some_and(|kind| !kind.eq_ignore_ascii_case("ROOM"))
                {
                    continue;
                }
                let hrefs = props.hrefs("calendar-user-address-set").unwrap_or_default();
                let address = CalendarUserAddresses::from_uris(hrefs.iter().map(String::as_str))
                    .addresses()
                    .iter()
                    .find_map(|address| CalendarAddress::parse(address).ok());
                let Some(address) = address else { continue };
                if rooms.iter().any(|known| known.address == address) {
                    continue;
                }
                let room = Room::new(address);
                rooms.push(
                    match props.get("displayname").filter(|name| !name.is_empty()) {
                        Some(name) => room.with_name(name),
                        None => room,
                    },
                );
            }
        }
        let coverage = if collections.is_empty() {
            RoomCoverage::NotListed
        } else {
            RoomCoverage::VisibleOnly
        };
        Ok(RoomList::new(rooms, coverage))
    }
}

/// The principal collections of `principal` that offer a search on `calendar-user-type`. A
/// collection that refuses the question is one that does not offer it.
async fn searchable_collections(
    exec: &dyn DavExecutor,
    principal: Option<&str>,
) -> Result<Vec<String>, CalDavError> {
    let Some(principal) = principal else {
        return Ok(Vec::new());
    };
    let answer = exec
        .send(
            DavMethod::Propfind,
            Target::Issued(principal),
            "0",
            COLLECTIONS.to_owned(),
        )
        .await?;
    // A principal that refuses or does not have the property names no collection to search.
    if matches!(answer.status, 403 | 404) {
        return Ok(Vec::new());
    }
    let named = answer.into_multistatus()?;
    let mut offered = Vec::new();
    let hrefs: Vec<&String> = named
        .responses
        .iter()
        .flat_map(|response| {
            response
                .props
                .hrefs("principal-collection-set")
                .unwrap_or_default()
        })
        .collect();
    for href in hrefs {
        let Ok(collection) = follow(exec, principal, href) else {
            continue;
        };
        let answer = exec
            .send(
                DavMethod::Report,
                Target::Issued(&collection),
                "0",
                SEARCHABLE.to_owned(),
            )
            .await?;
        if (200..300).contains(&answer.status) && offers(&answer.body, "calendar-user-type") {
            offered.push(collection);
        }
    }
    Ok(offered)
}

/// Whether a `principal-search-property-set` lists `property` as searchable.
fn offers(body: &str, property: &str) -> bool {
    let body = escape_stray_ampersands(body);
    let mut reader = Reader::from_str(&body);
    loop {
        match reader.read_event() {
            Ok(Event::Start(element) | Event::Empty(element)) => {
                if element.local_name().as_ref().eq_ignore_ascii_case(property) {
                    return true;
                }
            }
            Ok(Event::Eof) | Err(_) => return false,
            Ok(_) => {}
        }
    }
}

#[cfg(test)]
#[path = "rooms_tests.rs"]
mod tests;
