//! The lines one field of a card is written as.

use engine_core::contact::{
    ContactAddress, ContactCard, ContactField, ContactKind, ContactProperty, ContactResource,
    PropertyId, VcardVersion,
};

use crate::{
    date,
    escape::escape,
    line::encode_param,
    names::{context_type, feature_type, spelled},
    parse_fields::ADDRESS_SLOTS,
};

/// The lines that carry `field` of `card` in `version`.
#[allow(
    clippy::cognitive_complexity,
    reason = "one match with an arm per contact field; each arm is that field's mapping"
)]
pub(crate) fn field_lines(
    card: &ContactCard,
    field: ContactField,
    version: VcardVersion,
) -> Vec<String> {
    let v4 = version >= VcardVersion::V4;
    let mut lines = Vec::new();
    let mut push = |name: &'static str, params: Vec<String>, value: String| {
        lines.push(line(spelled(name, version), &params, &value));
    };
    match field {
        ContactField::Kind => {
            if v4 || card.kind != ContactKind::Individual {
                push("KIND", Vec::new(), escape(kind_text(&card.kind)));
            }
        }
        ContactField::Name => return crate::write_name::name_lines(card, version),
        ContactField::Nicknames => {
            for (id, nickname) in &card.nicknames {
                push(
                    "NICKNAME",
                    meta(id, nickname, version, &[]),
                    escape(&nickname.value.name),
                );
            }
        }
        ContactField::Emails => {
            for (id, email) in &card.emails {
                push(
                    "EMAIL",
                    meta(id, email, version, &[]),
                    escape(&email.value.address),
                );
            }
        }
        ContactField::Phones => {
            for (id, phone) in &card.phones {
                let features: Vec<&str> = phone
                    .value
                    .features
                    .iter()
                    .map(|f| feature_type(f, version))
                    .collect();
                let mut params = meta(id, phone, version, &features);
                // A `tel:` URI is a URI value, which is not text-escaped (`;ext=` is its own).
                let value = if phone.value.number.starts_with("tel:") {
                    if v4 {
                        params.push("VALUE=uri".into());
                    }
                    uri_value(&phone.value.number)
                } else {
                    escape(&phone.value.number)
                };
                push("TEL", params, value);
            }
        }
        ContactField::Addresses => {
            for (id, address) in &card.addresses {
                lines.extend(address_lines(id, address, version));
            }
        }
        ContactField::Organizations => {
            for (id, organization) in &card.organizations {
                // Each part escaped before the `;` joins them: escaping the joined string would
                // send one name holding literal semicolons.
                let mut parts = vec![escape(&organization.value.name)];
                parts.extend(
                    organization
                        .value
                        .units
                        .iter()
                        .map(|unit| escape(&unit.name)),
                );
                push("ORG", meta(id, organization, version, &[]), parts.join(";"));
            }
        }
        ContactField::Titles => {
            for (id, title) in &card.titles {
                // Written as the property it was read from: writing a `ROLE` as `TITLE` would
                // promote every role to a job title.
                let name = if title.value.kind.as_deref() == Some("role") {
                    "ROLE"
                } else {
                    "TITLE"
                };
                push(
                    name,
                    meta(id, title, version, &[]),
                    escape(&title.value.name),
                );
            }
        }
        ContactField::Anniversaries => {
            for (id, anniversary) in &card.anniversaries {
                let (dated, placed) = match anniversary.value.kind.as_deref() {
                    Some("birth") => ("BDAY", Some("BIRTHPLACE")),
                    Some("wedding") => ("ANNIVERSARY", None),
                    Some("death") => ("DEATHDATE", Some("DEATHPLACE")),
                    // JSContact kinds vCard has no property for.
                    _ => continue,
                };
                if !anniversary.value.date.is_empty() {
                    let (value, param) = date::write(&anniversary.value.date, version);
                    let mut params = meta(id, anniversary, version, &[]);
                    params.extend(param);
                    push(dated, params, value);
                }
                if let (Some(name), Some(place)) = (placed, &anniversary.value.place) {
                    push(name, Vec::new(), escape(place));
                }
            }
        }
        ContactField::Notes => {
            for (id, note) in &card.notes {
                push(
                    "NOTE",
                    meta(id, note, version, &[]),
                    escape(&note.value.note),
                );
            }
        }
        ContactField::Urls => resources(&mut lines, "URL", &card.urls, version),
        ContactField::OnlineServices => {
            for (id, service) in &card.online_services {
                let mut params = meta(id, service, version, &[]);
                if let Some(kind) = &service.value.service {
                    let name = if v4 { "SERVICE-TYPE" } else { "X-SERVICE-TYPE" };
                    params.push(format!("{name}={}", encode_param(kind)));
                }
                match (&service.value.uri, &service.value.user) {
                    (Some(uri), _) => push("IMPP", params, uri_value(uri)),
                    (None, Some(user)) => {
                        params.push("VALUE=text".into());
                        push("SOCIALPROFILE", params, escape(user));
                    }
                    (None, None) => {}
                }
            }
        }
        ContactField::Relations => {
            for (id, relation) in &card.relations {
                let Some(target) = relation.value.uri.as_ref().or(relation.value.uid.as_ref())
                else {
                    continue;
                };
                let kinds: Vec<&str> = relation.value.relation.iter().map(String::as_str).collect();
                let mut params = meta(id, relation, version, &kinds);
                let value = if is_uri(target) {
                    uri_value(target)
                } else {
                    params.push("VALUE=text".into());
                    escape(target)
                };
                push("RELATED", params, value);
            }
        }
        ContactField::Languages => {
            for (id, language) in &card.languages {
                push(
                    "LANG",
                    meta(id, language, version, &[]),
                    escape(&language.value.language),
                );
            }
        }
        ContactField::PersonalInfo => {
            for (id, info) in &card.personal_info {
                let name = match info.value.kind.as_str() {
                    "expertise" => "EXPERTISE",
                    "hobby" => "HOBBY",
                    "interest" => "INTEREST",
                    _ => continue,
                };
                push(
                    name,
                    meta(id, info, version, &[]),
                    escape(&info.value.value),
                );
            }
        }
        ContactField::Calendars => {
            for (id, calendar) in &card.calendars {
                let name = if calendar.value.kind.as_deref() == Some("freeBusy") {
                    "FBURL"
                } else {
                    "CALURI"
                };
                lines.extend(resource_line(name, id, calendar, version));
            }
        }
        ContactField::SchedulingAddresses => {
            resources(&mut lines, "CALADRURI", &card.scheduling_addresses, version);
        }
        ContactField::CryptoKeys => resources(&mut lines, "KEY", &card.crypto_keys, version),
        ContactField::Directories => {
            for (id, directory) in &card.directories {
                let name = if directory.value.kind.as_deref() == Some("directory") {
                    "ORG-DIRECTORY"
                } else {
                    "SOURCE"
                };
                lines.extend(resource_line(name, id, directory, version));
            }
        }
        ContactField::Keywords => {
            if !card.keywords.is_empty() {
                let keywords: Vec<String> = card.keywords.iter().map(|k| escape(k)).collect();
                push("CATEGORIES", Vec::new(), keywords.join(","));
            }
        }
        ContactField::TimeZone => {
            if let Some(zone) = &card.time_zone {
                // 3.0's `TZ` is an offset unless it says otherwise (RFC 2426 §3.4.1).
                let params = if v4 {
                    Vec::new()
                } else {
                    vec!["VALUE=text".into()]
                };
                push("TZ", params, escape(zone));
            }
        }
    }
    lines
}

fn address_lines(
    id: &PropertyId,
    address: &ContactProperty<ContactAddress>,
    version: VcardVersion,
) -> Vec<String> {
    let v4 = version >= VcardVersion::V4;
    let value = &address.value;
    let slots: Vec<String> = ADDRESS_SLOTS
        .iter()
        .map(|key| {
            value
                .components
                .get(*key)
                .map_or_else(String::new, |parts| {
                    parts
                        .iter()
                        .map(|part| escape(part))
                        .collect::<Vec<_>>()
                        .join(",")
                })
        })
        .collect();
    let mut params = meta(id, address, version, &[]);
    if v4 {
        for (name, param) in [
            ("LABEL", &value.full),
            ("CC", &value.country_code),
            ("GEO", &value.coordinates),
            ("TZ", &value.time_zone),
        ] {
            if let Some(param) = param {
                params.push(format!("{name}={}", encode_param(param)));
            }
        }
    }
    let mut lines = vec![line("ADR", &params, &slots.join(";"))];
    if let (false, Some(full)) = (v4, &value.full) {
        let types = meta(id, address, version, &[]);
        lines.push(line("LABEL", &types, &escape(full)));
    }
    lines
}

fn resources(
    lines: &mut Vec<String>,
    name: &'static str,
    values: &std::collections::BTreeMap<PropertyId, ContactProperty<ContactResource>>,
    version: VcardVersion,
) {
    for (id, resource) in values {
        lines.extend(resource_line(name, id, resource, version));
    }
}

/// The `MEMBER` lines of a group (Apple's `X-ADDRESSBOOKSERVER-MEMBER` in 3.0).
pub(crate) fn member_lines(card: &ContactCard, version: VcardVersion) -> Vec<String> {
    card.members
        .iter()
        .map(|(id, member)| {
            line(
                spelled("MEMBER", version),
                &meta(id, member, version, &[]),
                &escape(&member.value.uid),
            )
        })
        .collect()
}

/// One URI-valued property, or none for a resource with no URI (a photo a source holds by
/// reference only, fetched with `inline_photos`). An inline `data:` URI is written as 3.0's
/// `ENCODING=b`; any other URI as it is.
pub(crate) fn resource_line(
    name: &'static str,
    id: &PropertyId,
    resource: &ContactProperty<ContactResource>,
    version: VcardVersion,
) -> Option<String> {
    let uri = resource.value.uri.as_str();
    if uri.is_empty() {
        return None;
    }
    let v4 = version >= VcardVersion::V4;
    let mut params = meta(id, resource, version, &[]);
    let binary = matches!(name, "PHOTO" | "LOGO" | "SOUND" | "KEY");
    let inline = crate::photo::data_uri_rest(uri)
        .and_then(|rest| rest.split_once(','))
        .and_then(|(head, data)| Some((head.strip_suffix(";base64")?, data)));
    let value = match inline {
        Some((media, data)) if !v4 && binary => {
            params.push("ENCODING=b".into());
            if let Some((_, subtype)) = media.split_once('/') {
                params.push(format!(
                    "TYPE={}",
                    encode_param(&subtype.to_ascii_uppercase())
                ));
            }
            uri_value(data)
        }
        _ => {
            if v4 && let (Some(media), None) = (&resource.value.media_type, inline) {
                params.push(format!("MEDIATYPE={}", encode_param(media)));
            }
            if !v4 && binary {
                params.push("VALUE=uri".into());
            }
            uri_value(uri)
        }
    };
    Some(line(spelled(name, version), &params, &value))
}

/// The parameters every property carries: its contexts and `extra` types, its preference, and
/// in 4.0 its property id (RFC 9554 §4.8), where the id is one `PROP-ID` can hold.
fn meta<T>(
    id: &PropertyId,
    property: &ContactProperty<T>,
    version: VcardVersion,
    extra: &[&str],
) -> Vec<String> {
    let v4 = version >= VcardVersion::V4;
    let mut types: Vec<String> = property
        .contexts
        .iter()
        .map(|context| context_type(context).to_owned())
        .chain(extra.iter().map(|value| (*value).to_owned()))
        .collect();
    if !v4 && property.preference == Some(1) {
        types.push("pref".into());
    }
    let mut params = Vec::new();
    if !types.is_empty() {
        let types: Vec<String> = types.iter().map(|value| encode_param(value)).collect();
        params.push(format!("TYPE={}", types.join(",")));
    }
    if let (true, Some(rank)) = (v4, property.preference) {
        params.push(format!("PREF={rank}"));
    }
    let id = id.as_str();
    if v4
        && id.len() <= 255
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        params.push(format!("PROP-ID={id}"));
    }
    params
}

pub(crate) fn line(name: &str, params: &[String], value: &str) -> String {
    let mut line = name.to_owned();
    for param in params {
        line.push(';');
        line.push_str(param);
    }
    line.push(':');
    line.push_str(value);
    line
}

/// A URI as written: not text-escaped (a `data:` URI's `;` and `,` are its own syntax), with any
/// line break removed so that it cannot end the line.
fn uri_value(uri: &str) -> String {
    uri.replace(['\r', '\n'], "")
}

/// Whether `text` is a URI: no white space, and a scheme (RFC 3986 §3.1) before a `:`.
fn is_uri(text: &str) -> bool {
    !text.contains(char::is_whitespace)
        && text.split_once(':').is_some_and(|(scheme, _)| {
            scheme.len() > 1
                && scheme.starts_with(|ch: char| ch.is_ascii_alphabetic())
                && scheme
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.'))
        })
}

pub(crate) fn kind_text(kind: &ContactKind) -> &str {
    match kind {
        ContactKind::Individual => "individual",
        ContactKind::Organization => "org",
        ContactKind::Group => "group",
        ContactKind::Location => "location",
        ContactKind::Device => "device",
        ContactKind::Application => "application",
        ContactKind::Other(value) => value,
    }
}
