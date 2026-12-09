//! The rooms an account can book: `GET {root}/findRooms`
//! (<https://learn.microsoft.com/en-us/graph/api/user-findrooms>), as [`Rooms`].
//!
//! - **Beta only.** The reference documents `findRooms` under `/beta` and nowhere in v1.0
//!   ([`GraphClient::beta_url`](crate::transport::GraphClient)).
//! - **Work and school accounts only** (delegated, `User.Read`): a personal account fails with
//!   [`invalid_state`](engine_provider::ProviderError::invalid_state), as free/busy does.
//! - **Not the whole directory.** The reference says "up to the first 100 rooms in the tenant", and
//!   a room hidden from the address list is not returned. The list is therefore
//!   [`RoomCoverage::VisibleOnly`], never `Complete`.
//! - **Name and address only**: the answer is a list of `emailAddress`, so a room has no capacity
//!   here.

use async_trait::async_trait;
use engine_core::ids::AccountId;
use engine_provider::{CalendarAddress, ProviderResult, Room, RoomCoverage, RoomList, Rooms};
use serde_json::Value;

use crate::{json::opt_str, provider::GraphProvider};

#[async_trait]
impl Rooms for GraphProvider {
    async fn list_rooms(&self, _account: &AccountId) -> ProviderResult<RoomList> {
        self.require_work_account("rooms").await?;
        let client = self.client();
        let reply = client.get(&client.beta_url("/findRooms")).await?;
        Ok(RoomList::new(read(&reply), RoomCoverage::VisibleOnly))
    }
}

/// The rooms a `findRooms` reply lists. An entry with no readable address cannot be asked about
/// or invited, so it is left out.
fn read(reply: &Value) -> Vec<Room> {
    let entries = reply.get("value").and_then(Value::as_array);
    entries
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let address = CalendarAddress::parse(opt_str(entry, "address")?).ok()?;
            let room = Room::new(address);
            Some(
                match opt_str(entry, "name").filter(|name| !name.is_empty()) {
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
