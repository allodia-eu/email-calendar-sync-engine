//! What of a card a vCard carries, as comparable text: for checking that a card written by
//! [`write()`](crate::write) and read back, by [`parse`](crate::parse) or through a server, holds
//! what it was written from. Written once for every suite that checks a round trip.

use std::collections::{BTreeMap, BTreeSet};

use engine_core::contact::{ContactCard, ContactProperty, NameComponentKind, VcardVersion};

/// The fields of `card` a vCard of `version` carries, each as a set of values in text.
///
/// Property ids, labels and the provider's raw forms are left out, as are the values each
/// version has no property for (`contacts.md`, "vCard"): a 3.0 card keeps only the first
/// preference. The name is the `FN` the writer gives the card, which a card without a name takes
/// from its organisation or email address. A field with no value is absent, so two projections
/// compare equal exactly when every carried value matches.
#[must_use]
#[allow(
    clippy::cognitive_complexity,
    reason = "a flat projection with one block per field of a card; splitting would hide which \
              fields are compared"
)]
pub fn carried(
    card: &ContactCard,
    version: VcardVersion,
) -> BTreeMap<&'static str, BTreeSet<String>> {
    let v4 = version >= VcardVersion::V4;
    let mut fields: BTreeMap<&'static str, BTreeSet<String>> = BTreeMap::new();
    // A vCard carries a line break, not whether a CR came before it.
    let mut add = |field: &'static str, value: String| {
        fields
            .entry(field)
            .or_default()
            .insert(value.replace("\\r\\n", "\\n").replace("\r\n", "\n"));
    };
    add(
        "uid",
        format!("{:?}", card.uid.as_ref().map(engine_core::ids::Uid::as_str)),
    );
    add("kind", format!("{:?}", card.kind));
    add("name.full", crate::write_name::formatted_name(card));
    if let Some(name) = &card.name {
        for component in &name.components {
            add(
                "name.components",
                format!("{:?}={}", component.kind, component.value),
            );
        }
        // Both versions carry one phonetic string for the given names and one for the surnames:
        // the forms of several components are joined on write and read back onto the first, so
        // the joined string is all there is to compare (`contacts.md`, "vCard").
        for kind in [NameComponentKind::Given, NameComponentKind::Surname] {
            let forms: Vec<&str> = name
                .components
                .iter()
                .filter(|component| component.kind == kind)
                .filter_map(|component| component.phonetic.as_deref())
                .collect();
            if !forms.is_empty() {
                add("name.phonetic", format!("{kind:?}={}", forms.join(" ")));
            }
        }
        for (key, value) in &name.sort_as {
            if v4 || key == "surname" {
                add("name.sort_as", format!("{key}={value}"));
            }
        }
    }
    for value in card.nicknames.values() {
        add(
            "nicknames",
            format!("{}|{}", value.value.name, meta(value, v4)),
        );
    }
    for value in card.emails.values() {
        add(
            "emails",
            format!("{}|{}", value.value.address, meta(value, v4)),
        );
    }
    for value in card.phones.values() {
        let features: Vec<_> = value.value.features.iter().cloned().collect();
        add(
            "phones",
            format!(
                "{}|{}|{}",
                value.value.number,
                features.join(","),
                meta(value, v4)
            ),
        );
    }
    for value in card.addresses.values() {
        let address = &value.value;
        add(
            "addresses",
            format!(
                "{:?}|{:?}|{:?}|{:?}|{:?}|{}",
                address.components,
                address.full,
                address.country_code.as_ref().filter(|_| v4),
                address.coordinates.as_ref().filter(|_| v4),
                address.time_zone.as_ref().filter(|_| v4),
                meta(value, v4)
            ),
        );
    }
    for value in card.organizations.values() {
        let units: Vec<_> = value
            .value
            .units
            .iter()
            .map(|unit| unit.name.as_str())
            .collect();
        add(
            "organizations",
            format!("{}|{}", value.value.name, units.join(";")),
        );
    }
    for value in card.titles.values() {
        let kind = if value.value.kind.as_deref() == Some("role") {
            "role"
        } else {
            "title"
        };
        add("titles", format!("{kind}|{}", value.value.name));
    }
    for value in card.anniversaries.values() {
        let date = &value.value;
        if matches!(date.kind.as_deref(), Some("birth" | "wedding" | "death")) {
            add(
                "anniversaries",
                format!("{:?}|{}|{:?}", date.kind, date.date, date.place),
            );
        }
    }
    for value in card.notes.values() {
        add("notes", value.value.note.clone());
    }
    let resources = [
        ("urls", &card.urls),
        ("media", &card.media),
        ("calendars", &card.calendars),
        ("scheduling_addresses", &card.scheduling_addresses),
        ("crypto_keys", &card.crypto_keys),
        ("directories", &card.directories),
    ];
    for (field, values) in resources {
        for value in values.values().filter(|value| !value.value.uri.is_empty()) {
            let kind = match field {
                "media" | "calendars" | "directories" => value.value.kind.clone(),
                _ => None,
            };
            add(field, format!("{}|{kind:?}", value.value.uri));
        }
    }
    for value in card.online_services.values() {
        let service = &value.value;
        let user = service.user.as_ref().filter(|_| service.uri.is_none());
        add(
            "online_services",
            format!("{:?}|{:?}|{user:?}", service.service, service.uri),
        );
    }
    for value in card.relations.values() {
        let relation = &value.value;
        let kinds: Vec<_> = relation.relation.iter().cloned().collect();
        add(
            "relations",
            format!(
                "{}|{:?}",
                kinds.join(","),
                relation.uri.as_ref().or(relation.uid.as_ref())
            ),
        );
    }
    for value in card.languages.values() {
        add("languages", value.value.language.clone());
    }
    for value in card.members.values() {
        add("members", value.value.uid.clone());
    }
    for value in card.personal_info.values() {
        if matches!(
            value.value.kind.as_str(),
            "expertise" | "hobby" | "interest"
        ) {
            add(
                "personal_info",
                format!("{}|{}", value.value.kind, value.value.value),
            );
        }
    }
    for keyword in &card.keywords {
        add("keywords", keyword.clone());
    }
    if let Some(zone) = &card.time_zone {
        add("time_zone", zone.clone());
    }
    if let Some(created) = card.created {
        add("created", created.to_string());
    }
    if let Some(updated) = card.updated {
        add("updated", updated.to_string());
    }
    if let Some(props) = card
        .extended
        .get(crate::VCARD_PROPS)
        .and_then(|props| props.as_array())
    {
        for prop in props {
            add("vcard_props", prop_text(prop));
        }
    }
    fields
}

fn meta<T>(property: &ContactProperty<T>, v4: bool) -> String {
    let preference = if v4 {
        property.preference
    } else {
        property.preference.filter(|rank| *rank == 1)
    };
    let contexts: Vec<_> = property.contexts.iter().cloned().collect();
    format!("{}|{preference:?}", contexts.join(","))
}

/// A `vCardProps` entry as the line it is written as: a `text` value escaped, an `unknown` one
/// as it was read, so a text property and the same property read back compare equal.
fn prop_text(prop: &serde_json::Value) -> String {
    let Some([name, params, kind, values @ ..]) = prop.as_array().map(Vec::as_slice) else {
        return prop.to_string();
    };
    let values: Vec<String> = values
        .iter()
        .filter_map(serde_json::Value::as_str)
        .map(|value| {
            if kind.as_str() == Some("text") {
                crate::escape::escape(value)
            } else {
                value.to_owned()
            }
        })
        .collect();
    format!("{name}|{params}|{}", values.join(";"))
}
