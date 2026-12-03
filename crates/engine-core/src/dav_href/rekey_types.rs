//! [`RekeyIds`] for the engine-core types that hold DAV ids.

use super::RekeyIds;
use crate::{
    calendar::{Calendar, Event},
    contact::{AddressBook, ContactCard, ContactDraft, ContactPatch},
    membership::Memberships,
    people::{Person, PersonSource, PersonSourceId, SourcedValue},
    sync::SyncScope,
};

impl<T: RekeyIds + Ord + Clone> RekeyIds for Memberships<T> {
    fn rekey_ids(&mut self, rekey: &mut dyn FnMut(&str) -> String) {
        let mut ids: Vec<T> = self.iter().cloned().collect();
        ids.rekey_ids(rekey);
        if let Ok(rekeyed) = Self::new(ids) {
            *self = rekeyed;
        }
    }
}

impl RekeyIds for Event {
    fn rekey_ids(&mut self, rekey: &mut dyn FnMut(&str) -> String) {
        self.id.rekey_ids(rekey);
        self.calendars.rekey_ids(rekey);
    }
}

impl RekeyIds for ContactCard {
    fn rekey_ids(&mut self, rekey: &mut dyn FnMut(&str) -> String) {
        self.id.rekey_ids(rekey);
        self.address_books.rekey_ids(rekey);
    }
}

impl RekeyIds for ContactDraft {
    fn rekey_ids(&mut self, rekey: &mut dyn FnMut(&str) -> String) {
        let Self { address_book, card } = self;
        address_book.rekey_ids(rekey);
        card.rekey_ids(rekey);
    }
}

impl RekeyIds for Calendar {
    fn rekey_ids(&mut self, rekey: &mut dyn FnMut(&str) -> String) {
        self.id.rekey_ids(rekey);
    }
}

impl RekeyIds for AddressBook {
    fn rekey_ids(&mut self, rekey: &mut dyn FnMut(&str) -> String) {
        self.id.rekey_ids(rekey);
    }
}

impl RekeyIds for PersonSourceId {
    fn rekey_ids(&mut self, rekey: &mut dyn FnMut(&str) -> String) {
        let Self {
            account: _,
            contact,
        } = self;
        contact.rekey_ids(rekey);
    }
}

impl RekeyIds for PersonSource {
    fn rekey_ids(&mut self, rekey: &mut dyn FnMut(&str) -> String) {
        self.id.rekey_ids(rekey);
        self.card.rekey_ids(rekey);
    }
}

impl<T: Ord> RekeyIds for SourcedValue<T> {
    fn rekey_ids(&mut self, rekey: &mut dyn FnMut(&str) -> String) {
        self.sources.rekey_ids(rekey);
    }
}

impl RekeyIds for Person {
    fn rekey_ids(&mut self, rekey: &mut dyn FnMut(&str) -> String) {
        let Self {
            id: _,
            display_name: _,
            sources,
            kinds: _,
            names,
            emails,
            phones,
            organizations,
            titles,
            is_saved: _,
            is_writable: _,
        } = self;
        sources.rekey_ids(rekey);
        names.rekey_ids(rekey);
        emails.rekey_ids(rekey);
        phones.rekey_ids(rekey);
        organizations.rekey_ids(rekey);
        titles.rekey_ids(rekey);
    }
}

/// Only the two CalDAV and CardDAV collection scopes name a DAV id. Every other scope is listed,
/// so a new one is a compile error until it is classified: the Graph and Google ones hold
/// calendar and address-book ids that are not hrefs.
impl RekeyIds for SyncScope {
    fn rekey_ids(&mut self, rekey: &mut dyn FnMut(&str) -> String) {
        match self {
            Self::DavCollection { collection, .. } => collection.rekey_ids(rekey),
            Self::CardDavAddressBook { address_book, .. } => address_book.rekey_ids(rekey),
            Self::JmapType { .. }
            | Self::ImapMailboxList { .. }
            | Self::ImapMailbox { .. }
            | Self::DavCollectionList { .. }
            | Self::GraphFolderList { .. }
            | Self::GraphFolder { .. }
            | Self::GraphCalendarList { .. }
            | Self::GraphCalendar { .. }
            | Self::GraphContactFolderList { .. }
            | Self::GraphContacts { .. }
            | Self::GraphOrgContacts { .. }
            | Self::GraphDirectoryUsers { .. }
            | Self::GmailMessages { .. }
            | Self::GmailLabelList { .. }
            | Self::GoogleCalendarList { .. }
            | Self::GoogleCalendar { .. }
            | Self::GoogleContactSourceList { .. }
            | Self::GoogleContacts { .. }
            | Self::GoogleOtherContacts { .. }
            | Self::GoogleDirectoryPeople { .. }
            | Self::GoogleContactGroups { .. }
            | Self::CardDavAddressBookList { .. } => {}
        }
    }
}

/// A patch holds field values, never an id: listed so that the day it does, this stops compiling.
impl RekeyIds for ContactPatch {
    fn rekey_ids(&mut self, _rekey: &mut dyn FnMut(&str) -> String) {
        let Self { kind: _, fields: _ } = self;
    }
}
