//! The people, groups and rooms an account can see: JMAP Principals (RFC 9670, "JMAP Sharing"),
//! read for the address-to-principal step of free/busy (`crate::free_busy`) and for the room
//! listing ([`Rooms`]).
//!
//! - **Reached where the server lists `urn:ietf:params:jmap:principals`.**
//! - **A principal is asked about by its id, and an address is turned into one** by a
//!   `Principal/query` on `calendarAddress` where the server takes it, else by reading the
//!   principals the account can see and matching their `calendarAddress`
//!   (`docs/spec-deviations.md`, STALWART-NEW-1).
//! - **Rooms are the `location` principals.** A `resource` (a projector, a vehicle) is not a place
//!   to hold a meeting, and the participant kind a room is invited as is `location`. The list is
//!   what the account can see, so it says [`RoomCoverage::VisibleOnly`].

use async_trait::async_trait;
use engine_core::{ids::AccountId, scheduling::addresses_match};
use engine_provider::{
    CalendarAddress, ProviderError, ProviderResult, Room, RoomCoverage, RoomList, Rooms,
};
use serde_json::{Value, json};

use crate::{
    JmapProvider,
    error::JmapError,
    executor::Executor,
    request::{Request, capability},
    session::Session,
    session_accounts::JmapAccountId,
};

/// Whether the session gives this client an account whose principals it can read
/// ([`Session::extension_account`], the one lookup).
pub(crate) fn reachable(session: &Session) -> bool {
    principals_account(session).is_some()
}

/// The account `Principal/get` and `Principal/query` address.
pub(crate) fn principals_account(session: &Session) -> Option<&JmapAccountId> {
    session.extension_account(capability::PRINCIPALS)
}

/// The `urn:ietf:params:jmap:calendars` facet of a principal: how it is invited and asked about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CalendarFacet {
    /// The scheduling address, without a `mailto:` scheme.
    pub(crate) address: String,
    /// Whether the account may ask when the principal is busy; absent reads as allowed, and the
    /// server's own refusal then says otherwise.
    pub(crate) may_get_availability: bool,
}

/// One principal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Principal {
    pub(crate) id: String,
    /// `individual`, `group`, `resource`, `location` or `other` (RFC 9670 §2).
    pub(crate) kind: String,
    pub(crate) name: Option<String>,
    pub(crate) capacity: Option<u32>,
    pub(crate) calendar: Option<CalendarFacet>,
}

/// The principals `result` (a `Principal/get` answer) lists. An entry without an id is not
/// one.
pub(crate) fn parse(result: &Value) -> Vec<Principal> {
    let text = |value: &Value, key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    };
    result
        .get("list")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|principal| {
            let calendar = principal
                .get("capabilities")
                .and_then(|facets| facets.get(capability::CALENDARS))
                .and_then(|facet| {
                    let address = text(facet, "calendarAddress")?;
                    Some(CalendarFacet {
                        address: address
                            .strip_prefix("mailto:")
                            .map_or(address.clone(), str::to_owned),
                        may_get_availability: facet
                            .get("mayGetAvailability")
                            .and_then(Value::as_bool)
                            .unwrap_or(true),
                    })
                });
            Some(Principal {
                id: text(principal, "id")?,
                kind: text(principal, "type")?,
                name: text(principal, "name"),
                capacity: principal
                    .get("capacity")
                    .and_then(Value::as_u64)
                    .and_then(|value| u32::try_from(value).ok()),
                calendar,
            })
        })
        .collect()
}

/// What a listing asks of each principal.
const PROPERTIES: [&str; 4] = ["id", "type", "name", "capabilities"];

/// Every principal the account can see: one `Principal/get` with `ids: null`.
///
/// # Errors
///
/// [`JmapError::Method`] where the server refuses the listing, or the transport's.
pub(crate) async fn directory(
    executor: &dyn Executor,
    account: &JmapAccountId,
) -> Result<Vec<Principal>, JmapError> {
    list(executor, account, &PROPERTIES).await
}

/// [`directory`] naming `properties`.
async fn list(
    executor: &dyn Executor,
    account: &JmapAccountId,
    properties: &[&str],
) -> Result<Vec<Principal>, JmapError> {
    let mut request = Request::new([
        capability::CORE,
        capability::PRINCIPALS,
        capability::CALENDARS,
    ]);
    let get = request.invoke(
        "Principal/get",
        json!({
            "accountId": account,
            "ids": null,
            "properties": properties,
        }),
    );
    let response = executor.execute(&request).await?;
    Ok(parse(response.result(&get)?))
}

/// The principal `address` names among `principals`: the one whose calendar address matches it,
/// whatever the case or a `mailto:` scheme.
pub(crate) fn named<'a>(principals: &'a [Principal], address: &str) -> Option<&'a Principal> {
    principals.iter().find(|principal| {
        principal
            .calendar
            .as_ref()
            .is_some_and(|facet| addresses_match(&facet.address, address))
    })
}

/// The rooms among `principals`: the `location` ones that have an address to invite.
fn rooms(principals: &[Principal]) -> Vec<Room> {
    principals
        .iter()
        .filter(|principal| principal.kind == "location")
        .filter_map(|principal| {
            let facet = principal.calendar.as_ref()?;
            let mut room = Room::new(CalendarAddress::parse(&facet.address).ok()?);
            // Stalwart names a principal by its login, which is not a name to show.
            if let Some(name) = principal
                .name
                .as_deref()
                .filter(|name| !addresses_match(name, &facet.address))
            {
                room = room.with_name(name);
            }
            if let Some(capacity) = principal.capacity {
                room = room.with_capacity(capacity);
            }
            Some(room)
        })
        .collect()
}

#[async_trait]
impl Rooms for JmapProvider {
    async fn list_rooms(&self, _account: &AccountId) -> ProviderResult<RoomList> {
        let executor = self.executor();
        let account = principals_account(executor.session())
            .ok_or_else(|| ProviderError::invalid_state("this account lists no principals"))?;
        // `capacity` is a property a server may not know, and one that does not is entitled to
        // refuse the listing that names it (RFC 8620 §5.1): the rooms are then listed without it.
        let with_capacity = [
            PROPERTIES[0],
            PROPERTIES[1],
            PROPERTIES[2],
            "capacity",
            PROPERTIES[3],
        ];
        let principals = match list(executor, account, &with_capacity).await {
            Err(JmapError::Method { error_type, .. }) if error_type == "invalidArguments" => {
                directory(executor, account).await?
            }
            answer => answer?,
        };
        Ok(RoomList::new(rooms(&principals), RoomCoverage::VisibleOnly))
    }
}

#[cfg(test)]
#[path = "principals_tests.rs"]
mod tests;
