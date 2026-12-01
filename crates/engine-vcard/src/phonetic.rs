//! Phonetic names. Both versions are written as Apple's `X-PHONETIC-FIRST-NAME` and
//! `X-PHONETIC-LAST-NAME`: RFC 9554 §3's own form, a second `N` with the same `ALTID` and a
//! `PHONETIC` parameter, is refused by SabreDAV 4.7 (so by Nextcloud too), whose validator takes
//! two `N` for a cardinality error. That form is read, as a card from another client may hold it.
//! The `SCRIPT` parameter has no field in the model, so it is not read; a form with no system is
//! declared a script's (`PHONETIC_SYSTEM_SCRIPT`), as `PHONETIC=script` is.

use engine_core::contact::{ContactCard, ContactName, NameComponent, NameComponentKind};

use crate::{
    escape::{escape, split_escaped_list, split_escaped_raw, unescape},
    line::Line,
    parse::NAME_SLOTS,
};

const FIRST: &str = "X-PHONETIC-FIRST-NAME";
const LAST: &str = "X-PHONETIC-LAST-NAME";

/// Whether `line` carries a phonetic name rather than the name itself.
pub(crate) fn is_phonetic(line: &Line) -> bool {
    match line.name.as_str() {
        "N" => line.params.get("PHONETIC").is_some(),
        FIRST | LAST => true,
        _ => false,
    }
}

/// Gives each phonetic line's values to the components they describe.
pub(crate) fn attach(card: &mut ContactCard, lines: &[Line]) {
    for line in lines {
        let name = card.name.get_or_insert_with(ContactName::default);
        match line.name.as_str() {
            FIRST => set_all(name, &NameComponentKind::Given, &unescape(&line.value)),
            LAST => set_all(name, &NameComponentKind::Surname, &unescape(&line.value)),
            _ => {
                if let Some(system) = line.params.get("PHONETIC") {
                    name.phonetic_system = Some(system.to_ascii_lowercase());
                }
                let slots = split_escaped_raw(&line.value, ';');
                for (index, kind) in NAME_SLOTS.into_iter().enumerate() {
                    // The generation is repeated among the suffixes (RFC 9554 §2.2).
                    let Some(slot) = slots.get(index).filter(|_| index != 6) else {
                        continue;
                    };
                    for (nth, value) in split_escaped_list(slot, ',').into_iter().enumerate() {
                        set_nth(name, &kind, nth, value);
                    }
                }
            }
        }
    }
    if let Some(name) = &mut card.name {
        name.declare_phonetic_script();
    }
}

/// Puts `phonetic` on the first component of `kind`: 3.0 has one phonetic string per name part.
fn set_all(name: &mut ContactName, kind: &NameComponentKind, phonetic: &str) {
    set_nth(name, kind, 0, phonetic.to_owned());
}

fn set_nth(name: &mut ContactName, kind: &NameComponentKind, nth: usize, phonetic: String) {
    if phonetic.is_empty() {
        return;
    }
    let found = name
        .components
        .iter_mut()
        .filter(|component| &component.kind == kind)
        .nth(nth);
    match found {
        Some(component) => component.phonetic = Some(phonetic),
        // A phonetic form of a part the card does not spell out.
        None => name
            .components
            .push(NameComponent::new(kind.clone(), "").with_phonetic(phonetic)),
    }
}

/// The phonetic lines of either version: one string for the given names, one for the surnames.
pub(crate) fn name_lines(name: &ContactName) -> Vec<String> {
    [
        (FIRST, NameComponentKind::Given),
        (LAST, NameComponentKind::Surname),
    ]
    .into_iter()
    .filter_map(|(property, kind)| {
        let forms: Vec<&str> = name
            .components
            .iter()
            .filter(|component| component.kind == kind)
            .filter_map(|component| component.phonetic.as_deref())
            .collect();
        (!forms.is_empty()).then(|| format!("{property}:{}", escape(&forms.join(" "))))
    })
    .collect()
}
