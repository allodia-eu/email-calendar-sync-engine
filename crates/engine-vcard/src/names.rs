//! The property names each version spells, and the parameter values the model reads.

use engine_core::contact::{ContactField, VcardVersion};

/// Properties vCard 4.0 or its extensions define and 3.0 has no name for, with the name a 3.0
/// card carries each under: Apple's where one is in wide use, else the 4.0 name with `X-`.
const LEGACY: &[(&str, &str)] = &[
    ("KIND", "X-ADDRESSBOOKSERVER-KIND"),
    ("MEMBER", "X-ADDRESSBOOKSERVER-MEMBER"),
    ("ANNIVERSARY", "X-ANNIVERSARY"),
    ("RELATED", "X-ABRELATEDNAMES"),
    ("SOCIALPROFILE", "X-SOCIALPROFILE"),
    ("LANG", "X-LANG"),
    ("CREATED", "X-CREATED"),
    ("DEATHDATE", "X-DEATHDATE"),
    ("BIRTHPLACE", "X-BIRTHPLACE"),
    ("DEATHPLACE", "X-DEATHPLACE"),
    ("EXPERTISE", "X-EXPERTISE"),
    ("HOBBY", "X-HOBBY"),
    ("INTEREST", "X-INTEREST"),
    ("ORG-DIRECTORY", "X-ORG-DIRECTORY"),
];

/// The name `property` (its 4.0 name) is written under in `version`.
pub(crate) fn spelled(property: &'static str, version: VcardVersion) -> &'static str {
    if version >= VcardVersion::V4 {
        return property;
    }
    LEGACY
        .iter()
        .find(|(modern, _)| *modern == property)
        .map_or(property, |(_, legacy)| legacy)
}

/// The 4.0 name of a property read under `name` (upper-cased), whichever version spelled it.
pub(crate) fn canonical(name: &str) -> &str {
    LEGACY
        .iter()
        .find(|(_, legacy)| *legacy == name)
        .map_or(name, |(modern, _)| modern)
}

/// Every field, in the order the writer writes them.
pub(crate) const FIELDS: [ContactField; 21] = [
    ContactField::Kind,
    ContactField::Name,
    ContactField::Nicknames,
    ContactField::Emails,
    ContactField::Phones,
    ContactField::Addresses,
    ContactField::Organizations,
    ContactField::Titles,
    ContactField::Anniversaries,
    ContactField::Notes,
    ContactField::Urls,
    ContactField::OnlineServices,
    ContactField::Relations,
    ContactField::Languages,
    ContactField::PersonalInfo,
    ContactField::Calendars,
    ContactField::SchedulingAddresses,
    ContactField::CryptoKeys,
    ContactField::Directories,
    ContactField::Keywords,
    ContactField::TimeZone,
];

/// The properties (4.0 names) that carry `field`: a patch removes them all before it writes the
/// field again, and the writer writes the field as these alone.
pub(crate) fn properties_of(field: ContactField) -> &'static [&'static str] {
    match field {
        ContactField::Kind => &["KIND"],
        ContactField::Name => &[
            "FN",
            "N",
            "SORT-STRING",
            "X-PHONETIC-FIRST-NAME",
            "X-PHONETIC-LAST-NAME",
        ],
        ContactField::Nicknames => &["NICKNAME"],
        ContactField::Emails => &["EMAIL"],
        ContactField::Phones => &["TEL"],
        ContactField::Addresses => &["ADR", "LABEL"],
        ContactField::Organizations => &["ORG"],
        ContactField::Titles => &["TITLE", "ROLE"],
        ContactField::Anniversaries => &[
            "BDAY",
            "ANNIVERSARY",
            "DEATHDATE",
            "BIRTHPLACE",
            "DEATHPLACE",
        ],
        ContactField::Notes => &["NOTE"],
        ContactField::Urls => &["URL"],
        ContactField::OnlineServices => &["IMPP", "SOCIALPROFILE"],
        ContactField::Relations => &["RELATED"],
        ContactField::Languages => &["LANG"],
        ContactField::PersonalInfo => &["EXPERTISE", "HOBBY", "INTEREST"],
        ContactField::Calendars => &["CALURI", "FBURL"],
        ContactField::SchedulingAddresses => &["CALADRURI"],
        ContactField::CryptoKeys => &["KEY"],
        ContactField::Directories => &["SOURCE", "ORG-DIRECTORY"],
        ContactField::Keywords => &["CATEGORIES"],
        ContactField::TimeZone => &["TZ"],
    }
}

/// Whether some field is carried by the property `name` (its 4.0 name).
pub(crate) fn is_modelled(name: &str) -> bool {
    FIELDS
        .iter()
        .any(|field| properties_of(*field).contains(&name))
}

/// A JSContact context (RFC 9553 §1.5.1) as a vCard `TYPE` value: `private` is vCard's `home`;
/// any other context keeps its name.
pub(crate) fn context_type(context: &str) -> &str {
    if context == "private" {
        "home"
    } else {
        context
    }
}

/// A vCard `TYPE` value as a JSContact context, or `None` for a value that is no context:
/// `pref` (3.0's preference), `internet`/`x400` (3.0 email kinds), `voice` and the other
/// phone features, which the phone reads itself.
pub(crate) fn type_context(value: &str) -> Option<&str> {
    match value {
        "home" => Some("private"),
        "pref" | "internet" | "x400" => None,
        value if phone_feature(value).is_some() => None,
        value => Some(value),
    }
}

/// A vCard `TEL` type (RFC 6350 §6.4.1) as a JSContact phone feature (RFC 9553 §2.3.3): the two
/// name the same things, except that vCard's `cell` is JSContact's `mobile`.
pub(crate) fn phone_feature(value: &str) -> Option<&'static str> {
    Some(match value {
        "cell" | "mobile" => "mobile",
        "voice" => "voice",
        "text" | "msg" => "text",
        "fax" => "fax",
        "pager" => "pager",
        "video" => "video",
        "textphone" => "textphone",
        "main-number" => "main-number",
        _ => return None,
    })
}

/// A JSContact phone feature as the `TEL` type that carries it in `version`: 3.0 calls a
/// number that takes messages `msg` (RFC 2426 §3.3.1).
pub(crate) fn feature_type(feature: &str, version: VcardVersion) -> &str {
    match feature {
        "mobile" => "cell",
        "text" if version < VcardVersion::V4 => "msg",
        other => other,
    }
}
