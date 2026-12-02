//! The ids this adapter hands out, each built from a [`DavHref`] and from nothing else.
//!
//! `EventId` and its siblings are plain string newtypes, so nothing in their type says the string
//! is canonical. Inside this crate every id that leaves an adapter method passes through one of
//! these wrappers, whose only constructor is `From<DavHref>`, and is converted to the public id at
//! the trait boundary. `scripts/ci/check-dav-id-construction.sh` is the second net: it refuses
//! the public constructors anywhere else in the crate's sources, and this file is its one
//! exemption.

use engine_core::{
    dav_href::{DavHref, HrefContext},
    ids::{
        AddressBookId, CalendarId, ContactId, DavCollectionId, EventId, ProviderKey,
        SharedAccountId,
    },
};

use crate::{dav::Listed, error::CalDavError};

/// Defines an id wrapper: built from a [`DavHref`] only, read back as one, and converted to the
/// public id it stands for.
macro_rules! dav_id {
    ($(#[$meta:meta])* $name:ident => $public:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub(crate) struct $name(DavHref);

        impl From<DavHref> for $name {
            fn from(href: DavHref) -> Self {
                Self(href)
            }
        }

        impl From<$name> for $public {
            fn from(id: $name) -> Self {
                Self::from(id.0)
            }
        }

    };
}

/// Gives an id wrapper the accessor for the href it holds.
macro_rules! with_href {
    ($($name:ident),+) => {$(
        impl $name {
            /// The canonical href this id names.
            pub(crate) fn href(&self) -> &DavHref {
                &self.0
            }
        }
    )+};
}

with_href!(DavEventId, DavContactId, DavCalendarId, DavAddressBookId);

dav_id!(
    /// An event's id: the canonical href of its resource.
    DavEventId => EventId
);
dav_id!(
    /// A contact's id: the canonical href of its card.
    DavContactId => ContactId
);
dav_id!(
    /// A calendar's id: the canonical href of its collection.
    DavCalendarId => CalendarId
);
dav_id!(
    /// An address book's id: the canonical href of its collection.
    DavAddressBookId => AddressBookId
);
dav_id!(
    /// A collection of either kind, as a sync scope keys it.
    DavCollection => DavCollectionId
);
dav_id!(
    /// A shared account's handle: the canonical href of its principal.
    DavShared => SharedAccountId
);

/// What an id an adapter method was given is, read the way a listing's href is, whatever
/// spelling a host kept it in. Liberal in, canonical out: an old spelling still names its object.
fn refused() -> CalDavError {
    CalDavError::protocol("an id is not a DAV href")
}

impl DavEventId {
    /// The canonical form of `id`.
    pub(crate) fn incoming(id: &EventId, cx: &HrefContext) -> Result<Self, CalDavError> {
        DavHref::member(id.as_str(), cx)
            .map(Self::from)
            .map_err(|_| refused())
    }
}

impl DavContactId {
    /// The canonical form of `id`.
    pub(crate) fn incoming(id: &ContactId, cx: &HrefContext) -> Result<Self, CalDavError> {
        DavHref::member(id.as_str(), cx)
            .map(Self::from)
            .map_err(|_| refused())
    }
}

impl DavCalendarId {
    /// The canonical form of `id`.
    pub(crate) fn incoming(id: &CalendarId, cx: &HrefContext) -> Result<Self, CalDavError> {
        DavHref::collection(id.as_str(), cx)
            .map(Self::from)
            .map_err(|_| refused())
    }
}

impl DavAddressBookId {
    /// The canonical form of `id`.
    pub(crate) fn incoming(id: &AddressBookId, cx: &HrefContext) -> Result<Self, CalDavError> {
        DavHref::collection(id.as_str(), cx)
            .map(Self::from)
            .map_err(|_| refused())
    }
}

impl DavCollection {
    /// The scope key of the collection `key` names (a calendar's or an address book's id): its
    /// canonical form, or the key as it stands when it does not read (a scope is never refused,
    /// and nothing is listed under such a key).
    pub(crate) fn scope_of(key: &ProviderKey, cx: &HrefContext) -> DavCollectionId {
        DavHref::collection(key.as_str(), cx).map_or_else(
            |_| DavCollectionId::new(key.clone()),
            |href| Self::from(href).into(),
        )
    }
}

/// The key a refused listed member is kept under in a snapshot's `present` set: the href as the
/// server wrote it. A listed href that does not parse is not stored, but it exists, and a row
/// stored under it must not be deleted for a name this adapter cannot read. The one deliberate
/// departure from `respell(key) == key`.
pub(crate) fn verbatim_key(raw: &str) -> Option<ProviderKey> {
    ProviderKey::new(raw).ok()
}

/// The collection a member is in: its href up to the last slash.
pub(crate) fn collection_of(member: &DavHref, cx: &HrefContext) -> Option<DavHref> {
    let text = member.as_str();
    let end = text.rfind('/')?;
    DavHref::collection(&text[..=end], cx).ok()
}

/// The key a listed member is stored and tombstoned under: its id's. A member that does not read
/// has [`verbatim_key`], which is what keeps a row stored under it in a snapshot.
pub(crate) fn listed_key(listed: &Listed) -> Option<ProviderKey> {
    match &listed.member {
        Some(member) => Some(member_key(member)),
        None => verbatim_key(&listed.raw),
    }
}

/// The key a removal names: a member that reads. A removal of anything else names no row, since
/// no row is stored under a name that does not read.
pub(crate) fn removed_key(listed: &Listed) -> Option<ProviderKey> {
    listed.member.as_ref().map(member_key)
}

fn member_key(member: &DavHref) -> ProviderKey {
    EventId::from(DavEventId::from(member.clone()))
        .key()
        .clone()
}
