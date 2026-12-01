//! The crate's error type.

use engine_core::contact::{ContactField, VcardVersion};

/// Why a text could not be read as a vCard, or a card or patch could not be written as one.
///
/// Its messages name what was wrong, never a value from the card.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum VcardError {
    /// The text has no `BEGIN:VCARD` and `END:VCARD`.
    #[error("the text is not a vCard")]
    NotAVcard,
    /// The card has no `UID`, which every card in an address book has (RFC 6352 §5.1).
    #[error("a card is written to vCard only with a UID")]
    MissingUid,
    /// The version is read but not written.
    #[error("vCard {0} is not written")]
    UnsupportedVersion(VcardVersion),
    /// A patch's value for the field is not that field's shape.
    #[error("the patch value for {0:?} is not that field's shape")]
    InvalidField(ContactField),
}
