//! Reading the structured and resource properties of a vCard.

use std::collections::BTreeMap;

use engine_core::contact::{
    ContactAddress, ContactCard, ContactOnlineService, ContactProperty, ContactRelation,
    ContactResource, Organization, OrganizationUnit, PropertyId,
};

use crate::{
    escape::{split_escaped_list, split_escaped_raw, unescape},
    line::Line,
    names::type_context,
};

/// `ADR`'s slots (RFC 6350 §6.3.1), keyed as the model keys an address's components.
pub(crate) const ADDRESS_SLOTS: [&str; 7] = [
    "po_box", "extended", "street", "locality", "region", "postcode", "country",
];

/// One line being read: its text, its property id and its metadata.
pub(crate) struct Read<'a> {
    line: &'a Line,
    index: usize,
}

impl<'a> Read<'a> {
    pub(crate) fn new(line: &'a Line, index: usize) -> Self {
        Self { line, index }
    }

    /// The value, unescaped.
    pub(crate) fn text(&self) -> String {
        unescape(&self.line.value)
    }

    /// The property id: its `PROP-ID` (RFC 9554 §4.8), else `prefix` and the line's position.
    pub(crate) fn id(&self, prefix: &str) -> PropertyId {
        self.line
            .params
            .get("PROP-ID")
            .and_then(|id| PropertyId::new(id).ok())
            .unwrap_or_else(|| generated(prefix, self.index))
    }

    /// The id of the `at`th value of a list property (`NICKNAME:Jim,Jimmie`).
    pub(crate) fn nth_id(&self, prefix: &str, at: usize) -> PropertyId {
        if at == 0 {
            self.id(prefix)
        } else {
            generated(&format!("{prefix}-{}", self.index), at)
        }
    }

    /// `value` with the line's contexts (`TYPE`) and preference (`PREF`, or 3.0's `TYPE=pref`).
    pub(crate) fn decorate<T>(&self, value: T) -> ContactProperty<T> {
        let mut property = ContactProperty::new(value);
        property.contexts = self
            .line
            .params
            .types()
            .filter_map(|value| type_context(&value).map(str::to_owned))
            .collect();
        property.preference = self
            .line
            .params
            .get("PREF")
            .and_then(|rank| rank.trim().parse().ok())
            .or_else(|| self.line.params.types().any(|t| t == "pref").then_some(1));
        property
    }
}

/// Inserts `value` under `id`, or, where a property already holds `id` (a repeated `PROP-ID`),
/// under the first free `id-N`, so no property overwrites another.
pub(crate) fn put<T>(
    map: &mut BTreeMap<PropertyId, ContactProperty<T>>,
    id: PropertyId,
    value: ContactProperty<T>,
) {
    let base = id.as_str().to_owned();
    let mut free = id;
    let mut n = 1;
    while map.contains_key(&free) {
        free = generated(&base, n);
        n += 1;
    }
    map.insert(free, value);
}

fn generated(prefix: &str, index: usize) -> PropertyId {
    PropertyId::new(format!("{prefix}-{index}")).expect("a non-empty id")
}

pub(crate) fn address(line: &Line) -> ContactAddress {
    let slots = split_escaped_raw(&line.value, ';');
    let mut address = ContactAddress::default();
    for (slot, key) in slots.iter().zip(ADDRESS_SLOTS) {
        let values: Vec<String> = split_escaped_list(slot, ',')
            .into_iter()
            .filter(|value| !value.is_empty())
            .collect();
        if !values.is_empty() {
            address.components.insert(key.into(), values);
        }
    }
    let param = |name: &str| line.params.get(name).map(str::to_owned);
    address.full = param("LABEL");
    address.country_code = param("CC");
    address.coordinates = param("GEO");
    address.time_zone = param("TZ");
    address
}

/// Gives each 3.0 `LABEL` property (RFC 2426 §3.2.2) to the address of the same types that has
/// no formatted text yet; 4.0 carries it as the address's own `LABEL` parameter.
pub(crate) fn attach_labels(card: &mut ContactCard, labels: &[Line]) {
    for label in labels {
        let read = Read::new(label, 0);
        let contexts = read.decorate(()).contexts;
        match card
            .addresses
            .values_mut()
            .find(|address| address.value.full.is_none() && address.contexts == contexts)
        {
            Some(address) => address.value.full = Some(read.text()),
            // A label for no address is kept as it came.
            None => crate::extension::keep(card, label),
        }
    }
}

pub(crate) fn organization(line: &Line) -> Organization {
    // Escape-aware: `;` separates an organisation's units *and* is a character a name may hold,
    // escaped as `\;` (RFC 6350 §3.4). A plain split reads "Babbage\; Sons" as a firm called
    // `Babbage\` with a department called ` Sons`.
    let mut parts = split_escaped_list(&line.value, ';').into_iter();
    Organization {
        name: parts.next().unwrap_or_default(),
        units: parts
            .filter(|part| !part.is_empty())
            .map(|name| OrganizationUnit {
                name,
                ..OrganizationUnit::default()
            })
            .collect(),
        ..Organization::default()
    }
}

/// An `IMPP` (a URI) or a `SOCIALPROFILE` (RFC 9554 §3.4: a URI, or with `VALUE=text` a user
/// name), with the service its `SERVICE-TYPE` names.
pub(crate) fn online_service(line: &Line, impp: bool) -> ContactOnlineService {
    let value = unescape(&line.value);
    let text = !impp
        && line
            .params
            .get("VALUE")
            .is_some_and(|kind| kind.eq_ignore_ascii_case("text"));
    ContactOnlineService {
        service: line
            .params
            .get("SERVICE-TYPE")
            .or_else(|| line.params.get("X-SERVICE-TYPE"))
            .map(str::to_owned),
        user: text.then(|| value.clone()),
        uri: (!text).then_some(value),
    }
}

/// A `RELATED` (RFC 6350 §6.6.6): its types are the relation, its value the related card's
/// `UID`, a URI, or with `VALUE=text` a name.
pub(crate) fn relation(line: &Line) -> ContactRelation {
    ContactRelation {
        relation: line
            .params
            .types()
            .filter(|value| value != "pref")
            .collect(),
        uid: Some(unescape(&line.value)),
        uri: None,
    }
}

/// Reads a URI-valued property into `target`. A 3.0 inline value (`ENCODING=b`) becomes the
/// `data:` URI 4.0 writes, its media type from `TYPE` (`JPEG` is `image/jpeg`). A line with no
/// value names no resource and is not read; Nextcloud's example contact has two such `PHOTO`s.
pub(crate) fn resource(
    target: &mut BTreeMap<PropertyId, ContactProperty<ContactResource>>,
    read: &Read<'_>,
    prefix: &str,
    kind: Option<&str>,
) {
    let line = read.line;
    if line.value.trim().is_empty() {
        return;
    }
    let encoded = line
        .params
        .get("ENCODING")
        .is_some_and(|value| matches!(value.to_ascii_lowercase().as_str(), "b" | "base64"));
    // A 3.0 media property names its format in `TYPE` (`JPEG`, `WAVE`, `PGP-KEYS`): a subtype
    // of the top-level type the property holds.
    let binary = matches!(prefix, "photo" | "logo" | "sound" | "key");
    let format = binary
        .then(|| {
            line.params
                .types()
                .find(|value| !matches!(value.as_str(), "work" | "home" | "pref"))
        })
        .flatten();
    let mut media_type = line.params.get("MEDIATYPE").map(str::to_owned);
    if media_type.is_none() && encoded {
        let top = match prefix {
            "photo" | "logo" => "image",
            "sound" => "audio",
            _ => "application",
        };
        media_type = format.as_ref().map(|subtype| format!("{top}/{subtype}"));
    }
    let uri = if encoded {
        format!(
            "data:{};base64,{}",
            media_type.as_deref().unwrap_or("application/octet-stream"),
            line.value.trim()
        )
    } else {
        unescape(&line.value)
    };
    let mut property = read.decorate(ContactResource {
        uri,
        kind: kind.map(str::to_owned),
        media_type,
        title: None,
        fingerprint: None,
    });
    if let Some(format) = &format {
        // A format is no context.
        property.contexts.remove(format);
    }
    put(target, read.id(prefix), property);
}
