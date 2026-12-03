//! The name lines of a card: `FN`, `N` and the sort strings.

use engine_core::contact::{ContactCard, ContactName, NameComponentKind, VcardVersion};

use crate::{escape::escape, line::encode_param, parse::NAME_SLOTS, phonetic, write_fields::line};

/// The `FN` a card is written with: both versions require one, so a card without a name is
/// named by its organisation or, failing that, its first email address, as clients show it.
pub(crate) fn formatted_name(card: &ContactCard) -> String {
    card.display_name()
        .or_else(|| {
            card.organizations
                .values()
                .next()
                .map(|org| org.value.name.clone())
        })
        .or_else(|| {
            card.emails
                .values()
                .next()
                .map(|email| email.value.address.clone())
        })
        .unwrap_or_default()
}

/// `FN`, which both versions require, then `N` (required in 3.0, and written in 4.0 too) and its
/// sort strings.
pub(crate) fn name_lines(card: &ContactCard, version: VcardVersion) -> Vec<String> {
    let v4 = version >= VcardVersion::V4;
    let empty = ContactName::default();
    let name = card.name.as_ref().unwrap_or(&empty);
    let mut lines = vec![format!("FN:{}", escape(&formatted_name(card)))];
    let slot = |kinds: &[NameComponentKind]| -> String {
        name.components
            .iter()
            .filter(|component| kinds.contains(&component.kind))
            .map(|component| escape(&component.value))
            .collect::<Vec<_>>()
            .join(",")
    };
    // 3.0 has five slots, so a secondary surname joins the family names.
    let family = if v4 {
        slot(&[NameComponentKind::Surname])
    } else {
        slot(&[NameComponentKind::Surname, NameComponentKind::Surname2])
    };
    let mut slots = vec![family];
    slots.extend(
        NAME_SLOTS[1..5]
            .iter()
            .map(|kind| slot(std::slice::from_ref(kind))),
    );
    let second = slot(&[NameComponentKind::Surname2]);
    if v4 && !second.is_empty() {
        slots.push(second);
    }
    let sort: Vec<&str> = ["surname", "given"]
        .iter()
        .map(|key| name.sort_as.get(*key).map_or("", String::as_str))
        .collect();
    let sorted = sort.iter().any(|value| !value.is_empty());
    // `N` is optional in 4.0 but written even without parts, as 3.0 requires: Google's CardDAV
    // refuses a card without it (GOOGLE-4), and an empty one names nothing the card does not.
    if v4 {
        let mut params = Vec::new();
        if sorted {
            // One list, quoted whole (RFC 6350 §5.9); an item cannot hold the `,` between items.
            let items: Vec<String> = sort.iter().map(|value| value.replace(',', " ")).collect();
            params.push(format!(
                "SORT-AS={}",
                encode_param(items.join(",").trim_end_matches(','))
            ));
        }
        lines.push(line("N", &params, &slots.join(";")));
    } else if !v4 {
        lines.push(format!("N:{}", slots.join(";")));
        if let Some(surname) = name.sort_as.get("surname") {
            lines.push(format!("SORT-STRING:{}", escape(surname)));
        }
    }
    lines.extend(phonetic::name_lines(name));
    lines
}
