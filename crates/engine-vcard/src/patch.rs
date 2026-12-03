//! Applying a [`ContactPatch`] to a vCard as stored: the patched fields' properties are replaced,
//! every other line stays as it was.

use std::collections::{BTreeMap, BTreeSet};

use engine_core::{
    contact::{
        ContactCard, ContactField, ContactPatch, ContactProperty, FieldPatch, PropertyId,
        VcardVersion,
    },
    ids::{AddressBookId, ContactId},
    raw::RawVcard,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::{
    VcardError,
    escape::unescape,
    line::{Line, unfold},
    names::{canonical, properties_of},
    write::{join, uid_value},
    write_fields::field_lines,
};

/// Applies `patch` to the vCard `base`, in `base`'s own version.
///
/// Each patched field's properties are removed (by any name either version gives them), and a
/// field set to a value is written again as [`write()`](crate::write) writes it. Every other line,
/// unknown ones included, is kept.
///
/// # Errors
///
/// - [`VcardError::UnsupportedVersion`] for a vCard 2.1 card, which is read but not written.
/// - [`VcardError::InvalidField`] when a field's value is not that field's shape.
pub fn patch(base: &str, patch: &ContactPatch) -> Result<RawVcard, VcardError> {
    let mut lines = unfold(base);
    let version = version_of(&lines)?;
    // The name goes last: its `FN` falls back to the card's organisation and email address as
    // the patch leaves them.
    let edits = patch
        .fields
        .iter()
        .filter(|(field, _)| **field != ContactField::Name)
        .chain(
            patch
                .fields
                .iter()
                .filter(|(field, _)| **field == ContactField::Name),
        );
    for (field, edit) in edits {
        let value = match edit {
            FieldPatch::Set(value) => Some(value),
            FieldPatch::Clear => None,
        };
        replace(&mut lines, *field, value, version)?;
    }
    if let Some(kind) = &patch.kind {
        let value = match kind {
            FieldPatch::Set(kind) => Some(
                serde_json::to_value(kind)
                    .map_err(|_| VcardError::InvalidField(ContactField::Kind))?,
            ),
            FieldPatch::Clear => None,
        };
        replace(&mut lines, ContactField::Kind, value.as_ref(), version)?;
    }
    rewrite_uid(&mut lines, version);
    Ok(RawVcard::new(join(&lines)))
}

/// Writes a 4.0 card's `UID` line as [`write()`](crate::write) writes one: `UID:` and the value,
/// unescaped and written as a URI, with no group and no parameter (a `UID` carries none but
/// `VALUE`). A card served with its `UID` escaped as text (`UID:a\,b` from Stalwart,
/// `UID;VALUE=TEXT:a\,b` from Fastmail) then goes back in the form every server reads as the same
/// card; Fastmail refuses its own served form (FASTMAIL-1). A served value is read as escaped, so a
/// URI holding a raw `\` before `,` loses it; no surveyed server serves one. A 3.0 card's `UID` is
/// text, and stays as it was served.
fn rewrite_uid(lines: &mut [String], version: VcardVersion) {
    if version < VcardVersion::V4 {
        return;
    }
    for text in lines.iter_mut() {
        if let Some(line) = Line::parse(text).filter(|line| line.name == "UID") {
            *text = format!("UID:{}", uid_value(&unescape(&line.value), version));
        }
    }
}

fn replace(
    lines: &mut Vec<String>,
    field: ContactField,
    value: Option<&Value>,
    version: VcardVersion,
) -> Result<(), VcardError> {
    let names = properties_of(field);
    let removed = |line: &Line| names.contains(&canonical(&line.name));
    // A grouped property's companions (Apple's `item1.X-ABLabel`) go with it.
    let groups: BTreeSet<String> = lines
        .iter()
        .filter_map(|text| Line::parse(text))
        .filter(|line| removed(line))
        .filter_map(|line| line.group)
        .collect();
    lines.retain(|text| {
        Line::parse(text).is_none_or(|line| {
            !removed(&line)
                && line
                    .group
                    .as_ref()
                    .is_none_or(|group| !groups.contains(group))
        })
    });
    let mut scratch = ContactCard::default();
    if field == ContactField::Name {
        let rest = crate::parse(
            &join(lines),
            ContactId::try_from("patch").map_err(|_| VcardError::InvalidField(field))?,
            AddressBookId::try_from("patch").map_err(|_| VcardError::InvalidField(field))?,
        )?;
        scratch.organizations = rest.organizations;
        scratch.emails = rest.emails;
    }
    match value {
        Some(value) => set_field(&mut scratch, field, value)?,
        // Both versions require `FN`, and 3.0 `N`: a cleared name leaves them empty.
        None if field == ContactField::Name => {}
        None => return Ok(()),
    }
    let end = lines
        .iter()
        .position(|line| line.trim().eq_ignore_ascii_case("END:VCARD"))
        .unwrap_or(lines.len());
    lines.splice(end..end, field_lines(&scratch, field, version));
    Ok(())
}

/// The version the card states; a card that states none is written as 4.0.
fn version_of(lines: &[String]) -> Result<VcardVersion, VcardError> {
    let stated = lines
        .iter()
        .filter_map(|text| Line::parse(text))
        .find(|line| line.name == "VERSION")
        .and_then(|line| VcardVersion::from_token(&line.value));
    match stated {
        Some(VcardVersion::V2_1) => Err(VcardError::UnsupportedVersion(VcardVersion::V2_1)),
        Some(version) => Ok(version),
        None => Ok(VcardVersion::V4),
    }
}

/// Puts the patch value of `field` into `card`.
fn set_field(card: &mut ContactCard, field: ContactField, value: &Value) -> Result<(), VcardError> {
    fn decode<T: DeserializeOwned>(field: ContactField, value: &Value) -> Result<T, VcardError> {
        // The error is not kept: serde's text can quote the value, which is content.
        serde_json::from_value(value.clone()).map_err(|_| VcardError::InvalidField(field))
    }
    fn map<T: DeserializeOwned + Default>(
        field: ContactField,
        value: &Value,
    ) -> Result<BTreeMap<PropertyId, ContactProperty<T>>, VcardError> {
        decode(field, value)
    }
    match field {
        ContactField::Kind => card.kind = decode(field, value)?,
        ContactField::Name => card.name = Some(decode(field, value)?),
        ContactField::Nicknames => card.nicknames = map(field, value)?,
        ContactField::Emails => card.emails = map(field, value)?,
        ContactField::Phones => card.phones = map(field, value)?,
        ContactField::Addresses => card.addresses = map(field, value)?,
        ContactField::Organizations => card.organizations = map(field, value)?,
        ContactField::Titles => card.titles = map(field, value)?,
        ContactField::Anniversaries => card.anniversaries = map(field, value)?,
        ContactField::Notes => card.notes = map(field, value)?,
        ContactField::Urls => card.urls = map(field, value)?,
        ContactField::OnlineServices => card.online_services = map(field, value)?,
        ContactField::Relations => card.relations = map(field, value)?,
        ContactField::Languages => card.languages = map(field, value)?,
        ContactField::PersonalInfo => card.personal_info = map(field, value)?,
        ContactField::Calendars => card.calendars = map(field, value)?,
        ContactField::SchedulingAddresses => card.scheduling_addresses = map(field, value)?,
        ContactField::CryptoKeys => card.crypto_keys = map(field, value)?,
        ContactField::Directories => card.directories = map(field, value)?,
        ContactField::Keywords => card.keywords = decode::<BTreeSet<String>>(field, value)?,
        ContactField::TimeZone => card.time_zone = decode(field, value)?,
    }
    Ok(())
}

#[cfg(test)]
#[path = "patch_tests.rs"]
mod tests;
