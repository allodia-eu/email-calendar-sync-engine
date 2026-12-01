//! Properties the model has no field for, kept as RFC 9555 `vCardProps`: jCard arrays (RFC 7095
//! §3.3) in the card's extensions, under the key a JMAP card's own `vCardProps` arrive under.
//! The parser keeps every such property there and the writer writes them back, so a vendor
//! property survives a read and a write; a source with fields of its own and no vCard property
//! (Graph's phonetic names) puts them there in the same shape.

use engine_core::contact::ContactCard;
use serde_json::{Map, Value, json};

use crate::{
    escape::escape,
    line::{Line, encode_param},
    names::{canonical, is_modelled},
};

/// The extension key `vCardProps` live under.
pub const VCARD_PROPS: &str = "jscontact/vCardProps";

/// Properties the writer writes from the model itself, so a `vCardProps` entry naming one is
/// not written twice.
const STRUCTURAL: &[&str] = &[
    "BEGIN", "END", "VERSION", "UID", "REV", "CREATED", "PRODID", "MEMBER", "PHOTO", "LOGO",
    "SOUND",
];

/// Adds `line` to the card's `vCardProps`, its value as sent (jCard's `unknown` type).
pub(crate) fn keep(card: &mut ContactCard, line: &Line) {
    let mut params = Map::new();
    if let Some(group) = &line.group {
        params.insert("group".into(), json!(group));
    }
    for (name, values) in &line.params.0 {
        let key = if name.is_empty() {
            "type".to_owned()
        } else {
            name.to_ascii_lowercase()
        };
        // A repeated parameter (`TYPE=a;TYPE=b`) keeps every value.
        let mut all: Vec<Value> = match params.remove(&key) {
            Some(Value::Array(earlier)) => earlier,
            Some(earlier) => vec![earlier],
            None => Vec::new(),
        };
        all.extend(values.iter().map(|value| json!(value)));
        let value = match all.as_slice() {
            [one] => one.clone(),
            _ => Value::Array(all),
        };
        params.insert(key, value);
    }
    let entry = json!([
        line.name.to_ascii_lowercase(),
        params,
        "unknown",
        line.value
    ]);
    push(card, entry);
}

/// Adds a text property (`["x-name", {}, "text", value]`) to the card's `vCardProps`.
pub fn add_text_property(card: &mut ContactCard, name: &str, value: &str) {
    push(
        card,
        json!([name.to_ascii_lowercase(), Map::new(), "text", value]),
    );
}

fn push(card: &mut ContactCard, entry: Value) {
    let mut props = match card.extended.get(VCARD_PROPS) {
        Some(Value::Array(props)) => props.clone(),
        _ => Vec::new(),
    };
    props.push(entry);
    card.extended.set(VCARD_PROPS, Value::Array(props));
}

/// The content lines of the card's `vCardProps`. An entry that is not a jCard property, or that
/// names a property the writer writes from the model, is skipped.
pub(crate) fn lines(card: &ContactCard) -> Vec<String> {
    let Some(Value::Array(props)) = card.extended.get(VCARD_PROPS) else {
        return Vec::new();
    };
    props.iter().filter_map(line).collect()
}

fn line(entry: &Value) -> Option<String> {
    let [name, params, kind, values @ ..] = entry.as_array()?.as_slice() else {
        return None;
    };
    let name = name.as_str()?.to_ascii_uppercase();
    // A `LABEL` here is one that named no address (the writer writes an address's own).
    let modelled = name != "LABEL"
        && (is_modelled(canonical(&name)) || STRUCTURAL.contains(&canonical(&name)));
    if modelled || !is_name(&name) || values.is_empty() {
        return None;
    }
    let mut head = String::new();
    let params = params.as_object()?;
    if let Some(group) = params
        .get("group")
        .and_then(Value::as_str)
        .filter(|group| is_name(group))
    {
        head.push_str(group);
        head.push('.');
    }
    head.push_str(&name);
    for (key, value) in params
        .iter()
        .filter(|(key, _)| *key != "group" && is_name(key))
    {
        let values: Vec<String> = match value {
            Value::Array(values) => values
                .iter()
                .filter_map(Value::as_str)
                .map(encode_param)
                .collect(),
            other => vec![encode_param(other.as_str()?)],
        };
        head.push(';');
        head.push_str(&key.to_ascii_uppercase());
        head.push('=');
        head.push_str(&values.join(","));
    }
    let kind = kind.as_str()?;
    let text = |value: &Value| -> Option<String> {
        let value = value.as_str()?;
        if kind == "text" {
            Some(escape(value))
        } else {
            // Kept as it was read, from one content line: a line break cannot be in it, and
            // one put there must not end the line and start a property of its own.
            (!value.contains(['\r', '\n'])).then(|| value.to_owned())
        }
    };
    let value = values
        .iter()
        .map(text)
        .collect::<Option<Vec<_>>>()?
        .join(",");
    Some(format!("{head}:{value}"))
}

/// Whether `text` is a name a property, parameter or group may have: RFC 6350 §3.3's letters,
/// digits and `-`, and the `_` some clients write, so that nothing a host put in `vCardProps`
/// writes syntax.
fn is_name(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}
