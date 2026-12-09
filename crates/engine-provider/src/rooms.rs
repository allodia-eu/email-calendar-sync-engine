//! Meeting rooms and other bookable resources: [`Rooms`], reached through
//! [`Provider::rooms`](crate::Provider::rooms).
//!
//! A room is asked about like a person: its [`address`](Room::address) goes into a
//! [`FreeBusyQuery`](crate::FreeBusyQuery), and into an invitation as a resource
//! ([`Invitee::with_kind`](crate::Invitee::with_kind)).

use async_trait::async_trait;
use engine_core::ids::AccountId;

use crate::{CalendarAddress, ProviderResult};

/// A room or similar resource an account can book.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Room {
    /// The address that is asked about and invited.
    pub address: CalendarAddress,
    /// The name the server gives it.
    pub name: Option<String>,
    /// How many people it holds, where the server says.
    pub capacity: Option<u32>,
}

impl Room {
    /// A room at `address`, with no name or capacity.
    #[must_use]
    pub fn new(address: CalendarAddress) -> Self {
        Self {
            address,
            name: None,
            capacity: None,
        }
    }

    /// States the name the server gives it.
    #[must_use]
    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// States how many people it holds.
    #[must_use]
    pub fn with_capacity(mut self, capacity: u32) -> Self {
        self.capacity = Some(capacity);
        self
    }
}

/// How much of the directory a [`RoomList`] holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum RoomCoverage {
    /// Every room the server has.
    Complete,
    /// Only the rooms this account can see or has subscribed to, as Google lists only the rooms
    /// in the user's calendar list. A room missing from it may still exist.
    VisibleOnly,
    /// This server lists no rooms (CalDAV on a server with no directory to search). A room can
    /// still be invited by its address, so an empty list says nothing about which rooms exist.
    NotListed,
}

/// The rooms an account can book.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct RoomList {
    /// The rooms.
    pub rooms: Vec<Room>,
    /// How much of the directory `rooms` is.
    pub coverage: RoomCoverage,
}

impl RoomList {
    /// A list of `rooms` that is `coverage` of the directory.
    #[must_use]
    pub fn new(rooms: Vec<Room>, coverage: RoomCoverage) -> Self {
        Self { rooms, coverage }
    }
}

/// Listing the rooms an account can book.
///
/// An adapter whose server has a room directory implements this and answers `Some(self)` from
/// [`Provider::rooms`](crate::Provider::rooms); `None` where it has none.
#[async_trait]
pub trait Rooms: Send + Sync {
    /// The rooms the account can book, with how complete the list is.
    ///
    /// # Errors
    ///
    /// A classified [`ProviderError`](crate::ProviderError) when the server cannot be asked.
    async fn list_rooms(&self, account: &AccountId) -> ProviderResult<RoomList>;
}
