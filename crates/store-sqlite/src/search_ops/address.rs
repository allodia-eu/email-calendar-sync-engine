//! The `from:`/`to:`/`cc:` filters over the `mail_address` junction.
//!
//! A whole address (`local@domain`) matches that address and nothing else, so `a@example.com`
//! never finds `ba@example.com`. Any other value (a name, part of one, a domain) matches every
//! address **or display name** containing it, ignoring ASCII case: what a person typing `dennis`
//! into a sender field means.

use engine_core::search_index::normalize_addr;

use super::{Filter, Param};

/// `EXISTS` on the address junction: the message has a `field` address matching one of
/// `values`. Blank values are dropped; with none left there is nothing to narrow by.
pub(super) fn address_filter(filter: &mut Filter, field: &str, values: &[String]) {
    let mut alternatives = Vec::new();
    let mut params = vec![Param::Text(field.to_owned())];
    for value in values.iter().map(|value| normalize_addr(value)) {
        if value.is_empty() {
            continue;
        }
        if is_whole_address(&value) {
            alternatives.push("a.addr = ?");
            params.push(Param::Text(value));
        } else {
            let pattern = format!("%{}%", escape_like(&value));
            alternatives.push(r"a.addr LIKE ? ESCAPE '\' OR a.name LIKE ? ESCAPE '\'");
            params.push(Param::Text(pattern.clone()));
            params.push(Param::Text(pattern));
        }
    }
    if alternatives.is_empty() {
        return;
    }
    let clause = format!(
        "EXISTS (SELECT 1 FROM mail_address a WHERE a.scope_key = mi.scope_key \
         AND a.provider_key = mi.provider_key AND a.field = ? AND ({}))",
        alternatives.join(" OR ")
    );
    filter.and(&clause, params);
}

/// Whether `value` names one mailbox: something on both sides of an `@`.
fn is_whole_address(value: &str) -> bool {
    value
        .split_once('@')
        .is_some_and(|(local, domain)| !local.is_empty() && !domain.is_empty())
}

/// Escapes `LIKE`'s wildcards and its escape character, so a typed `%` or `_` is a character
/// to find rather than a pattern.
fn escape_like(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        if matches!(ch, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_something_on_both_sides_of_an_at_is_a_whole_address() {
        assert!(is_whole_address("a@example.com"));
        assert!(!is_whole_address("dennis"));
        assert!(!is_whole_address("@example.com"));
        assert!(!is_whole_address("dennis@"));
    }

    #[test]
    fn wildcards_and_the_escape_are_escaped() {
        assert_eq!(escape_like(r"a%b_c\d"), r"a\%b\_c\\d");
    }

    #[test]
    fn blank_values_add_no_filter() {
        let mut filter = Filter::default();
        address_filter(&mut filter, "from", &["  ".to_owned()]);
        assert_eq!(filter.sql, "");
        assert_eq!(filter.params.len(), 0);
    }
}
