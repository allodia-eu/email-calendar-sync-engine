//! The rooms an account can book, as [`Rooms`] on the calendar provider.
//!
//! Listing every room of a Workspace needs an administrator's scope (the Admin SDK Directory's
//! `resources.calendars.list`), which a user's token does not hold. So the list is the rooms in
//! the user's own calendar list (`calendarList.list`): an entry whose id ends in
//! `@resource.calendar.google.com`, named by its `summary`. A room the user has not added to the
//! list is not in it, so the coverage is [`RoomCoverage::VisibleOnly`]. The entry carries no
//! capacity.

use async_trait::async_trait;
use engine_core::ids::AccountId;
use engine_provider::{CalendarAddress, ProviderResult, Room, RoomCoverage, RoomList, Rooms};
use serde_json::Value;

use crate::{cal_fetch, calendar::GoogleCalendarProvider, json::opt_str};

/// What ends the id of a room's calendar.
const ROOM_SUFFIX: &str = "@resource.calendar.google.com";

#[async_trait]
impl Rooms for GoogleCalendarProvider {
    async fn list_rooms(&self, _account: &AccountId) -> ProviderResult<RoomList> {
        let entries = cal_fetch::calendar_list(self.client()).await?;
        Ok(RoomList::new(read(&entries), RoomCoverage::VisibleOnly))
    }
}

/// The rooms among `calendarList` entries.
fn read(entries: &[Value]) -> Vec<Room> {
    entries
        .iter()
        .filter_map(|entry| {
            let id = opt_str(entry, "id").filter(|id| id.ends_with(ROOM_SUFFIX))?;
            let room = Room::new(CalendarAddress::parse(id).ok()?);
            Some(
                match opt_str(entry, "summary").filter(|name| !name.is_empty()) {
                    Some(name) => room.with_name(name),
                    None => room,
                },
            )
        })
        .collect()
}

#[cfg(test)]
#[path = "rooms_tests.rs"]
mod tests;
