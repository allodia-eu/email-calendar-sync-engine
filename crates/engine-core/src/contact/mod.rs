//! Provider-neutral contacts normalized on the JSContact data model.
//!
//! Provider records remain account-scoped and lossless. Cross-account
//! coalescing lives in [`crate::people`], never in these source objects.

mod address_book;
mod model;
mod property;
mod vcard_version;
mod write;

pub use address_book::AddressBook;
pub use model::{
    Anniversary, ContactAddress, ContactCard, ContactEmail, ContactKind, ContactLanguage,
    ContactMember, ContactName, ContactNickname, ContactNote, ContactOnlineService, ContactPhone,
    ContactRelation, ContactResource, ContactSourceClass, NameComponent, NameComponentKind,
    Organization, OrganizationUnit, PHONETIC_SYSTEM_SCRIPT, PersonalInfo, Title,
};
pub use property::{ContactProperty, PropertyId};
pub use vcard_version::VcardVersion;
pub use write::{ContactDraft, ContactField, ContactFieldSet, ContactPatch, FieldPatch};
