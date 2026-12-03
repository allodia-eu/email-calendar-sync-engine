//! Writing a [`ContactCard`] as a vCard 4.0 (RFC 6350, mapped as RFC 9555 maps JSContact) or
//! 3.0 (RFC 2426) card.
//!
//! What the writer emits is what [`parse`](crate::parse) reads back: the two share the escaping,
//! the property names of each version (`names`) and the date forms (`date`).

use engine_core::{
    contact::{ContactCard, ContactFieldSet, VcardVersion},
    raw::RawVcard,
};

use crate::{
    VcardError, date,
    escape::{escape, escape_uri},
    extension,
    line::fold,
    names::{FIELDS, spelled},
    write_fields::{field_lines, member_lines, resource_line},
};

/// Writes `card` as one vCard in `version`.
///
/// Every field the model holds is written, in the properties [`parse`](crate::parse) reads;
/// what a vCard has no property for is not (the field mapping is in the crate docs). The
/// card's `vCardProps` are written back as they were read. Lines are folded at 75 octets and
/// end in CRLF.
///
/// # Errors
///
/// - [`VcardError::MissingUid`] when the card has no [`uid`](ContactCard::uid): a card in an
///   address book must have one (RFC 6352 §5.1), and only the caller knows the identity to give it,
///   so the writer never mints one.
/// - [`VcardError::UnsupportedVersion`] for vCard 2.1, which is read but not written.
pub fn write(card: &ContactCard, version: VcardVersion) -> Result<RawVcard, VcardError> {
    let uid = card.uid.as_ref().ok_or(VcardError::MissingUid)?;
    if version < VcardVersion::V3 {
        return Err(VcardError::UnsupportedVersion(version));
    }
    let mut lines = vec![
        "BEGIN:VCARD".to_owned(),
        format!("VERSION:{version}"),
        format!("UID:{}", uid_value(uid.as_str(), version)),
    ];
    for field in FIELDS {
        lines.extend(field_lines(card, field, version));
    }
    lines.extend(member_lines(card, version));
    for (id, media) in &card.media {
        let name = match media.value.kind.as_deref() {
            Some("logo") => "LOGO",
            Some("sound") => "SOUND",
            _ => "PHOTO",
        };
        lines.extend(resource_line(name, id, media, version));
    }
    if let Some(created) = card.created {
        lines.push(format!(
            "{}:{}",
            spelled("CREATED", version),
            date::write_timestamp(created)
        ));
    }
    if let Some(updated) = card.updated {
        lines.push(format!("REV:{}", date::write_timestamp(updated)));
    }
    lines.extend(extension::lines(card));
    lines.push("END:VCARD".to_owned());
    Ok(RawVcard::new(join(&lines)))
}

/// A `UID`'s value as written: a URI in 4.0 (RFC 6350 §6.7.6), whose `,` and `;` stay as they
/// are, and text in 3.0 (RFC 2426 §3.6.7), escaped as text. Fastmail reads a 4.0 `UID` without
/// unescaping it, so `a\,b` would be another card there (FASTMAIL-1). A `\` is no URI character
/// and is still written `\\`, which the other servers read back as `\` and Fastmail does not: no
/// spelling of a `UID` holding one is the same card on both.
pub(crate) fn uid_value(uid: &str, version: VcardVersion) -> String {
    if version >= VcardVersion::V4 {
        escape_uri(uid)
    } else {
        escape(uid)
    }
}

/// The lines, folded, each ended with CRLF.
pub(crate) fn join(lines: &[String]) -> String {
    let mut text = String::new();
    for line in lines {
        text.push_str(&fold(line));
        text.push_str("\r\n");
    }
    text
}

/// The fields [`write()`] writes and [`patch`](crate::patch) sets: every field the model has.
#[must_use]
pub fn written_fields() -> ContactFieldSet {
    ContactFieldSet::from_fields(FIELDS)
}

#[cfg(test)]
#[path = "write_tests.rs"]
mod tests;
