//! `engine-vcard`: the vCard layer. [`parse`] reads a vCard (4.0, 3.0 or 2.1) into a
//! [`ContactCard`](engine_core::contact::ContactCard), [`write()`] writes a card as vCard 4.0
//! (RFC 6350, mapped as RFC 9555 maps JSContact) or 3.0 (RFC 2426), and [`patch`] applies a
//! [`ContactPatch`](engine_core::contact::ContactPatch) to a vCard as stored.
//!
//! What [`write()`] emits, [`parse`] reads back: every field of the model, in the properties
//! `docs/agent-guidance/contacts.md` ("vCard") lists, with what a vCard has no property for.
//!
//! # Why this is a crate, and not part of the CardDAV adapter
//!
//! vCard is not a CardDAV format. A host exports a contact as a `.vcf` file, a migration writes
//! a card read from a source with no vCard (Graph, Google People) into a CardDAV book, and a
//! webmail offers a download, none of them through CardDAV. So the parser and the writer sit
//! beside the model they read and write, as `engine-ical` does for iCalendar, and
//! `provider-caldav` is one of their callers.

#[cfg(feature = "conformance")]
pub mod conformance;
mod date;
mod error;
mod escape;
mod extension;
mod line;
mod names;
mod parse;
mod parse_fields;
mod patch;
mod phonetic;
mod photo;
#[cfg(test)]
mod test_cards;
mod write;
mod write_fields;
mod write_name;

pub use error::VcardError;
pub use extension::{VCARD_PROPS, add_text_property};
pub use parse::{is_single_card, parse, uid};
pub use patch::patch;
pub use photo::inline_photos;
pub use write::{write, written_fields};
