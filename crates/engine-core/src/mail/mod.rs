//! The normalized mail domain model.
//!
//! A [`Message`] is a provider object identified by a [`crate::ids::MessageId`],
//! belonging to a non-empty set of [`Mailbox`] collections via
//! [`crate::membership::Memberships`], carrying [`Keyword`]s as its state axis,
//! and projecting the RFC 5322 headers into a typed [`Envelope`]. Collections
//! carry a normalized [`MailboxRole`] distinct from their id and name, and the caller's
//! [`MailboxAccess`] — rights live on the collection because that is the only level at
//! which the protocols answer "may I change this?". A message's
//! [`ThreadRef`] — and a whole [`Thread`] — carry [`ThreadProvenance`].
//!
//! The three axes are kept separate throughout: object identity, collection
//! membership, and keyword state, with [`Category`] a further state axis. A [`LabelId`] names
//! a person's tag on whichever of them its provider keeps it. See `modeling.md`.

mod access;
mod address;
mod body;
mod category;
mod content;
mod flags;
mod header;
mod importance;
mod keyword;
mod label;
mod label_list;
mod list_row;
mod mailbox;
mod mailbox_name;
mod message;
mod metadata;
mod payload;
mod role;
mod state;
mod thread;

pub use access::MailboxAccess;
pub use address::{EmailAddress, EmailAddressGroup};
pub use body::EmailBodyPart;
pub use category::{Category, CategoryError};
pub use content::{
    AttachmentPartId, InlinePart, MessageAttachment, MessageAttachmentContent, MessageBody,
};
pub use flags::MailFlags;
pub use header::{EmailHeader, Envelope};
pub use importance::{Importance, ImportanceHeaders};
pub use keyword::{Keyword, KeywordError, SystemKeyword};
pub use label::{LabelId, LabelIdError, LabelMailboxes};
pub use label_list::{
    Label, LabelAxis, LabelColour, LabelColours, LabelRename, LabelSupport, Rgb, RgbError,
    keyword_for_label,
};
pub use list_row::{ListStart, MailListRow, MailPosition};
pub use mailbox::{Mailbox, MailboxKind};
pub use mailbox_name::{MailboxNameError, validate_mailbox_name};
pub use message::Message;
pub use metadata::MessageMetadata;
pub use payload::{MailContent, StoredContent};
pub use role::MailboxRole;
pub use state::{MailState, MailStateChange, StoredState};
pub use thread::{Thread, ThreadProvenance, ThreadRef};
