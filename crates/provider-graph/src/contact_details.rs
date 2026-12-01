//! The Graph `contact` properties beyond names, endpoints and the organisation: nickname, instant
//! messaging, the people named on the card, profession, timestamps, and the Outlook fields that
//! no JSContact property holds.

use engine_core::{
    contact::{
        ContactCard, ContactNickname, ContactOnlineService, ContactProperty, ContactRelation, Title,
    },
    time::UtcDateTime,
};
use serde_json::Value;

use crate::{contact_normalize::property_id, error::GraphError};

/// Outlook fields with no JSContact property, and the vCard property each is kept as in the
/// card's `vCardProps`: Apple's phonetic company name, which iOS and macOS read, and Outlook's
/// own for the rest. (The phonetic given name and surname are the name components' own.)
const VCARD_ONLY: [(&str, &str); 4] = [
    ("yomiCompanyName", "X-PHONETIC-ORG"),
    ("initials", "X-MS-INITIALS"),
    ("fileAs", "X-MS-FILE-AS"),
    ("officeLocation", "X-MS-OFFICE-LOCATION"),
];

/// The people a contact names, by Graph property, and the relation each is (Google People's
/// names for the same relations).
const RELATED: [(&str, &str); 3] = [
    ("spouseName", "spouse"),
    ("assistantName", "assistant"),
    ("manager", "manager"),
];

pub(crate) fn details(value: &Value, card: &mut ContactCard) -> Result<(), GraphError> {
    if let Some(nickname) = text(value, "nickName") {
        card.nicknames.insert(
            property_id("nickname")?,
            ContactProperty::new(ContactNickname::new(nickname)),
        );
    }
    for (index, address) in texts(value, "imAddresses").enumerate() {
        // An address with a scheme (`sip:`) is a URI; Outlook also keeps bare handles.
        let uri = address
            .split_once(':')
            .is_some_and(|(scheme, _)| !scheme.is_empty() && !scheme.contains(['@', ' ']));
        card.online_services.insert(
            property_id(&format!("im-{index}"))?,
            ContactProperty::new(ContactOnlineService {
                service: None,
                user: (!uri).then(|| address.to_owned()),
                uri: uri.then(|| address.to_owned()),
            }),
        );
    }
    for (key, relation) in RELATED {
        if let Some(name) = text(value, key) {
            card.relations
                .insert(property_id(relation)?, related(relation, name));
        }
    }
    for (index, child) in texts(value, "children").enumerate() {
        card.relations.insert(
            property_id(&format!("child-{index}"))?,
            related("child", child),
        );
    }
    if let Some(profession) = text(value, "profession") {
        card.titles.insert(
            property_id("profession")?,
            ContactProperty::new(Title {
                name: profession.into(),
                kind: Some("role".into()),
                organization_id: None,
            }),
        );
    }
    card.created = timestamp(value, "createdDateTime");
    card.updated = timestamp(value, "lastModifiedDateTime");
    for (key, property) in VCARD_ONLY {
        if let Some(text) = text(value, key) {
            engine_vcard::add_text_property(card, property, text);
        }
    }
    Ok(())
}

/// A person the card names, by name alone: Graph holds no reference to another card.
fn related(relation: &str, name: &str) -> ContactProperty<ContactRelation> {
    ContactProperty::new(ContactRelation {
        relation: [relation.to_owned()].into(),
        uid: Some(name.to_owned()),
        uri: None,
    })
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
}

fn texts<'a>(value: &'a Value, key: &str) -> impl Iterator<Item = &'a str> {
    value
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|text| !text.trim().is_empty())
}

fn timestamp(value: &Value, key: &str) -> Option<UtcDateTime> {
    text(value, key).and_then(|text| UtcDateTime::parse_rfc3339(text).ok())
}

#[cfg(test)]
#[path = "contact_details_tests.rs"]
mod tests;
