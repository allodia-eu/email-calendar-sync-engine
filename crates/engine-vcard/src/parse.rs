//! Raw-preserving vCard 4.0, 3.0 and 2.1 normalization.

use engine_core::{
    contact::{
        Anniversary, ContactCard, ContactEmail, ContactKind, ContactLanguage, ContactMember,
        ContactName, ContactNickname, ContactNote, ContactPhone, ContactProperty, NameComponent,
        NameComponentKind, PersonalInfo, PropertyId, Title,
    },
    ids::{AddressBookId, ContactId, Uid},
    membership::Memberships,
    raw::RawVcard,
};

use crate::{
    VcardError, date,
    escape::{split_escaped_list, split_escaped_raw, unescape},
    extension,
    line::{Line, unfold},
    names::{canonical, phone_feature},
    parse_fields::{
        Read, address, attach_labels, online_service, organization, put, relation, resource,
    },
    phonetic,
};

/// Reads one vCard (4.0, 3.0, or 2.1 as far as it shares 3.0's syntax: quoted-printable values
/// and other charsets are not decoded) into a [`ContactCard`] named `id` in `address_book`.
///
/// The card keeps the text as [`RawVcard`]. A property the model has no field for is kept in
/// the card's `vCardProps` ([`VCARD_PROPS`](crate::VCARD_PROPS)), so [`write()`](crate::write)
/// writes it back. A malformed optional property does not lose the card: what cannot be read is
/// skipped, and the raw text still holds it. The card is not writable until the caller says so
/// ([`ContactCard::is_writable`]).
///
/// # Errors
///
/// [`VcardError::NotAVcard`] when the text has no `BEGIN:VCARD` and `END:VCARD`.
pub fn parse(
    text: &str,
    id: ContactId,
    address_book: AddressBookId,
) -> Result<ContactCard, VcardError> {
    let lines = unfold(text);
    let marked = |marker: &str| {
        lines
            .iter()
            .any(|line| line.trim().eq_ignore_ascii_case(marker))
    };
    if !marked("BEGIN:VCARD") || !marked("END:VCARD") {
        return Err(VcardError::NotAVcard);
    }
    let mut card = ContactCard::new(id, Memberships::of_one(address_book));
    card.uid = card_uid(&lines);
    let mut labels = Vec::new();
    let mut phonetics = Vec::new();
    for (index, text) in lines.iter().enumerate() {
        if let Some(line) = Line::parse(text) {
            if phonetic::is_phonetic(&line) {
                phonetics.push(line);
            } else {
                property(&mut card, &line, index, &mut labels);
            }
        }
    }
    attach_labels(&mut card, &labels);
    phonetic::attach(&mut card, &phonetics);
    card.raw_vcard = Some(RawVcard::new(text));
    Ok(card)
}

fn property(card: &mut ContactCard, line: &Line, index: usize, labels: &mut Vec<Line>) {
    let read = Read::new(line, index);
    match canonical(&line.name) {
        "BEGIN" | "END" | "VERSION" | "UID" | "PRODID" => {}
        "KIND" => card.kind = kind(&line.value),
        "FN" => card.name.get_or_insert_with(ContactName::default).full = Some(read.text()),
        "N" => structured_name(card, line),
        "SORT-STRING" => {
            card.name
                .get_or_insert_with(ContactName::default)
                .sort_as
                .insert("surname".into(), read.text());
        }
        "NICKNAME" => {
            for (at, name) in split_escaped_list(&line.value, ',').into_iter().enumerate() {
                put(
                    &mut card.nicknames,
                    read.nth_id("nickname", at),
                    read.decorate(ContactNickname::new(name)),
                );
            }
        }
        "EMAIL" => {
            let email = read.decorate(ContactEmail::new(read.text()));
            put(&mut card.emails, read.id("email"), email);
        }
        "TEL" => {
            let phone = ContactPhone {
                number: read.text(),
                features: line
                    .params
                    .types()
                    .filter_map(|value| phone_feature(&value))
                    .map(str::to_owned)
                    .collect(),
            };
            put(&mut card.phones, read.id("phone"), read.decorate(phone));
        }
        "ADR" => {
            put(
                &mut card.addresses,
                read.id("address"),
                read.decorate(address(line)),
            );
        }
        "LABEL" => labels.push(line.clone()),
        "ORG" => {
            put(
                &mut card.organizations,
                read.id("organization"),
                read.decorate(organization(line)),
            );
        }
        name @ ("TITLE" | "ROLE") => {
            let title = Title {
                name: read.text(),
                kind: Some(name.to_ascii_lowercase()),
                ..Title::default()
            };
            put(&mut card.titles, read.id("title"), read.decorate(title));
        }
        name @ ("BDAY" | "ANNIVERSARY" | "DEATHDATE") => {
            let kind = match name {
                "BDAY" => "birth",
                "ANNIVERSARY" => "wedding",
                _ => "death",
            };
            let date = Anniversary {
                date: date::read(&unescape(&line.value), &line.params),
                kind: Some(kind.into()),
                place: None,
            };
            put(
                &mut card.anniversaries,
                read.id("anniversary"),
                read.decorate(date),
            );
        }
        name @ ("BIRTHPLACE" | "DEATHPLACE") => {
            let kind = if name == "BIRTHPLACE" {
                "birth"
            } else {
                "death"
            };
            place(card, kind, read.text());
        }
        "NOTE" => {
            put(
                &mut card.notes,
                read.id("note"),
                read.decorate(ContactNote::new(read.text())),
            );
        }
        "URL" => resource(&mut card.urls, &read, "url", None),
        "PHOTO" | "LOGO" | "SOUND" => {
            let kind = line.name.to_ascii_lowercase();
            resource(&mut card.media, &read, &kind, Some(&kind));
        }
        "KEY" => resource(&mut card.crypto_keys, &read, "key", None),
        "CALURI" => resource(&mut card.calendars, &read, "calendar", Some("calendar")),
        "FBURL" => resource(&mut card.calendars, &read, "free-busy", Some("freeBusy")),
        "CALADRURI" => resource(&mut card.scheduling_addresses, &read, "scheduling", None),
        "SOURCE" => resource(&mut card.directories, &read, "directory", Some("entry")),
        "ORG-DIRECTORY" => {
            resource(&mut card.directories, &read, "directory", Some("directory"));
        }
        name @ ("IMPP" | "SOCIALPROFILE") => {
            let service = online_service(line, name == "IMPP");
            put(
                &mut card.online_services,
                read.id("online-service"),
                read.decorate(service),
            );
        }
        "RELATED" => {
            // Its types are the relation, not contexts.
            let mut related = read.decorate(relation(line));
            related.contexts.clear();
            put(&mut card.relations, read.id("relation"), related);
        }
        "LANG" => {
            let language = ContactLanguage::new(read.text());
            put(
                &mut card.languages,
                read.id("language"),
                read.decorate(language),
            );
        }
        "MEMBER" => {
            let member = ContactMember::new(read.text());
            put(&mut card.members, read.id("member"), read.decorate(member));
        }
        name @ ("EXPERTISE" | "HOBBY" | "INTEREST") => {
            let info = PersonalInfo {
                kind: name.to_ascii_lowercase(),
                value: read.text(),
            };
            put(
                &mut card.personal_info,
                read.id("personal-info"),
                read.decorate(info),
            );
        }
        "CATEGORIES" => card.keywords.extend(
            split_escaped_list(&line.value, ',')
                .into_iter()
                .filter(|keyword| !keyword.is_empty()),
        ),
        "TZ" => card.time_zone = Some(read.text()),
        "REV" => card.updated = date::read_timestamp(&line.value),
        "CREATED" => card.created = date::read_timestamp(&line.value),
        _ => extension::keep(card, line),
    }
}

/// A card's `UID`, decided one way for every path that reads one (a synced card, a card to
/// import): the value of its first `UID` property, in any group, trimmed and unescaped. A value
/// no `Uid` takes (empty, or over its 1024 octets) is none: no identity to keep, and never a
/// reason to lose the card. The raw vCard keeps it as sent.
#[must_use]
pub fn uid(text: &str) -> Option<Uid> {
    card_uid(&unfold(text))
}

/// Whether `text` holds exactly one vCard: one `BEGIN:VCARD` and one `END:VCARD`.
#[must_use]
pub fn is_single_card(text: &str) -> bool {
    let lines = unfold(text);
    let count = |marker: &str| {
        lines
            .iter()
            .filter(|line| line.trim().eq_ignore_ascii_case(marker))
            .count()
    };
    count("BEGIN:VCARD") == 1 && count("END:VCARD") == 1
}

fn card_uid(lines: &[String]) -> Option<Uid> {
    lines.iter().find_map(|text| {
        let line = Line::parse(text)?;
        (line.name == "UID").then(|| Uid::new(unescape(line.value.trim())).ok())
    })?
}

fn kind(value: &str) -> ContactKind {
    match value.trim().to_ascii_lowercase().as_str() {
        "individual" => ContactKind::Individual,
        "org" => ContactKind::Organization,
        "group" => ContactKind::Group,
        "location" => ContactKind::Location,
        "device" => ContactKind::Device,
        "application" => ContactKind::Application,
        other => ContactKind::Other(other.to_owned()),
    }
}

/// `N`'s slots (RFC 6350 §6.2.2, and the two RFC 9554 §2.2 adds): family, given, additional,
/// prefixes, suffixes, secondary family, generation.
pub(crate) const NAME_SLOTS: [NameComponentKind; 7] = [
    NameComponentKind::Surname,
    NameComponentKind::Given,
    NameComponentKind::Middle,
    NameComponentKind::Prefix,
    NameComponentKind::Suffix,
    NameComponentKind::Surname2,
    NameComponentKind::Suffix,
];

fn structured_name(card: &mut ContactCard, line: &Line) {
    let name = card.name.get_or_insert_with(ContactName::default);
    // Two nested separators: `;` between slots, `,` between values within one slot. Both honour
    // escaping, so split raw and unescape at the leaf.
    let slots = split_escaped_raw(&line.value, ';');
    for (index, kind) in NAME_SLOTS.into_iter().enumerate() {
        let Some(slot) = slots.get(index) else {
            continue;
        };
        for value in split_escaped_list(slot, ',') {
            // RFC 9554 repeats the generation among the suffixes, for readers of five slots.
            let repeated = index == 6
                && name
                    .components
                    .iter()
                    .any(|known| known.kind == kind && known.value == value);
            if !value.is_empty() && !repeated {
                name.components
                    .push(NameComponent::new(kind.clone(), value));
            }
        }
    }
    let sort_as = line.params.list("SORT-AS").map(str::to_owned);
    for (key, value) in ["surname", "given"].into_iter().zip(sort_as) {
        if !value.is_empty() {
            name.sort_as.insert(key.into(), value);
        }
    }
}

/// Puts `place` on the card's date of `kind`, or on a date of its own when it has none.
fn place(card: &mut ContactCard, kind: &str, place: String) {
    let dated = card
        .anniversaries
        .values_mut()
        .find(|date| date.value.kind.as_deref() == Some(kind));
    if let Some(date) = dated {
        date.value.place = Some(place);
        return;
    }
    let id = PropertyId::new(format!("{kind}-place")).expect("a non-empty id");
    put(
        &mut card.anniversaries,
        id,
        ContactProperty::new(Anniversary {
            date: String::new(),
            kind: Some(kind.into()),
            place: Some(place),
        }),
    );
}

#[cfg(test)]
#[path = "parse_tests.rs"]
mod tests;
