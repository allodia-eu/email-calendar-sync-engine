//! Which version of its reader each kind of scope is read by.
//!
//! A store holds what the engine made of a server's bytes. When the engine starts making something
//! else of them, the objects already stored keep the older reading, and a delta never brings them
//! again: the server has not changed them. So each kind of scope has a **reader version**, a store
//! records it with every cursor, and a cursor another version recorded counts as none: the next
//! pass over that scope is a snapshot, which reads every object again (`store-and-sync.md`).
//!
//! # When to raise one
//!
//! Raise the number of every kind whose stored objects a change reads differently, and of no other,
//! in the same change:
//!
//! - a value is decoded, flattened or classified another way, or an object the adapter could not
//!   read and skipped can be read now: its cursor has passed it;
//! - a field is read that was not before, where the default a stored object loads with is wrong or
//!   would stay. A JMAP collection list is a delta, so a mailbox nobody changes keeps the default.
//!   A Graph delta link carries the `$select` it was made with, so only a new snapshot asks for
//!   another property;
//! - what `engine-core` or a shared crate derives from an object changes. Several kinds then go
//!   through the same code, and each of them is raised: the mail index and its search text reach
//!   every message kind, meeting detection every event kind, and the iCalendar reader CalDAV and,
//!   for its `RRULE`s, Google.
//!
//! A field that is merely new, and right when absent, needs nothing. Neither does a fix to how an
//! adapter *syncs*: it marks its own cursor (`imap-smtp.md`, `CURSOR_VERSION`).
//!
//! # What version 1 reads
//!
//! What a stored object of each kind may be relied on to hold, where an older reading differed:
//!
//! - **Messages**: sender and recipient addresses are in the search text; the thread id says
//!   whether the provider or the engine gave it; the stated importance; over IMAP the sent instant;
//!   over Graph the person's categories; over Gmail no membership for a category, `CHAT` or
//!   superstar label.
//! - **Mailboxes**: the caller's rights (JMAP `myRights`, IMAP `MYRIGHTS`); a Gmail user label is a
//!   label and not a folder.
//! - **Calendars**: the caller's rights on JMAP; whether the calendar is shown only where the
//!   provider says so; its provenance.
//! - **Events**: one participant per address, the organizer included (Google, Graph); meetings with
//!   every way in, also those only a vendor property, location or description names; reminders, and
//!   what an overridden occurrence states of its own. Over Graph the organizer's own `UID`, the
//!   whole description, and the zone the event was authored in.
//! - **Contacts**: a `uid` only where the source has one; every field the model has a place for
//!   (Graph, CardDAV), with the rest in `vCardProps`.
//!
//! A later version says beside its number what it reads differently.

use super::{JmapDataType, SyncScope};

impl SyncScope {
    /// The version of the reader that turns this scope's server data into stored objects. Raise
    /// it, for the kinds a change affects, when stored objects must be read again; see the notes
    /// at the top of this file for when that is.
    ///
    /// One exhaustive match, so a new kind of scope does not compile until it has a version.
    #[must_use]
    #[expect(
        clippy::match_same_arms,
        reason = "one arm per reader, so that raising one cannot raise another"
    )]
    pub fn reader_version(&self) -> u32 {
        match self {
            Self::JmapType { data_type, .. } => match data_type {
                JmapDataType::Email => 1,
                JmapDataType::Mailbox => 1,
                JmapDataType::Thread => 1,
                JmapDataType::EmailSubmission => 1,
                JmapDataType::Calendar => 1,
                JmapDataType::CalendarEvent => 1,
                JmapDataType::AddressBook => 1,
                JmapDataType::ContactCard => 1,
                JmapDataType::Other(_) => 1,
            },
            Self::ImapMailboxList { .. } => 1,
            Self::ImapMailbox { .. } => 1,
            Self::DavCollectionList { .. } => 1,
            Self::DavCollection { .. } => 1,
            Self::GraphFolderList { .. } => 1,
            Self::GraphFolder { .. } => 1,
            Self::GraphCalendarList { .. } => 1,
            Self::GraphCalendar { .. } => 1,
            Self::GraphContactFolderList { .. } => 1,
            Self::GraphContacts { .. } => 1,
            Self::GraphOrgContacts { .. } => 1,
            Self::GraphDirectoryUsers { .. } => 1,
            Self::GmailMessages { .. } => 1,
            Self::GmailLabelList { .. } => 1,
            Self::GoogleCalendarList { .. } => 1,
            Self::GoogleCalendar { .. } => 1,
            Self::GoogleContactSourceList { .. } => 1,
            Self::GoogleContacts { .. } => 1,
            Self::GoogleOtherContacts { .. } => 1,
            Self::GoogleDirectoryPeople { .. } => 1,
            Self::GoogleContactGroups { .. } => 1,
            Self::CardDavAddressBookList { .. } => 1,
            Self::CardDavAddressBook { .. } => 1,
        }
    }
}
