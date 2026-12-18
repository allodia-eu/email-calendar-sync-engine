//! A [`MailQuery`] as the criteria of one IMAP `UID SORT`.
//!
//! Every criterion the query states must hold, and the values of one field are alternatives, as
//! the store and JMAP read them. A query this module cannot state is **refused**, never trimmed:
//! a search that quietly drops a filter shows the person mail they asked not to see.
//!
//! A string is a quoted string where it is printable ASCII, else a non-synchronizing literal
//! (`{n+}`, RFC 7888), whose length the server counts: the bytes after it are data, whatever
//! they hold, so a term with a line break in it cannot start a command. A quoted string can
//! hold no line break, and none reaches the command outside a literal.

use engine_core::{
    error::FailureClass,
    mail::{Keyword, SystemKeyword},
};
use engine_provider::{ProviderError, ProviderResult};
use engine_search::{MailQuery, query::TextField};

use crate::{
    capability::Literals,
    transport_command::{format_imap_date, quote},
};

/// The criteria of `query`, for `UID SORT … UTF-8 <criteria>`: `ALL` for an empty query.
///
/// An empty or white space only term matches everything, so it adds no criterion (and a query of
/// nothing else is `ALL`).
///
/// # Errors
///
/// [`FailureClass::InvalidState`], naming the ability a server search lacks, for a location
/// term, an attachment filter, a mailbox or label term, a keyword that is not an IMAP atom, a
/// term holding a NUL, and (with `LITERAL-`) a term needing a literal over 4096 bytes.
pub(crate) fn criteria(query: &MailQuery, literals: Literals) -> ProviderResult<String> {
    if query.has_attachment.is_some() {
        return Err(refused("an attachment filter"));
    }
    if !query.mailbox.is_empty() || !query.label.is_empty() {
        return Err(refused(
            "a mailbox or label filter (a search runs in the one folder it is given)",
        ));
    }
    let mut parts = Vec::new();
    for term in query.text.unscoped.iter().filter(|term| !blank(term)) {
        parts.push(format!("TEXT {}", string(term, literals)?));
    }
    for term in &query.text.scoped {
        match term.field {
            TextField::Subject if blank(&term.text) => {}
            TextField::Subject => parts.push(format!("SUBJECT {}", string(&term.text, literals)?)),
            TextField::Location => return Err(refused("a location filter")),
        }
    }
    for (key, values) in [("FROM", &query.from), ("TO", &query.to), ("CC", &query.cc)] {
        let each = values
            .iter()
            .filter(|value| !blank(value))
            .map(|value| Ok(format!("{key} {}", string(value, literals)?)))
            .collect::<ProviderResult<Vec<_>>>()?;
        parts.extend(any_of(each));
    }
    let keywords = query
        .keyword
        .iter()
        .map(|value| keyword(value))
        .collect::<ProviderResult<Vec<_>>>()?;
    parts.extend(any_of(keywords));
    if let Some(after) = query.after {
        parts.push(format!("SINCE {}", day(after)?));
    }
    if let Some(before) = query.before {
        parts.push(format!("BEFORE {}", day(before)?));
    }
    if parts.is_empty() {
        parts.push("ALL".to_owned());
    }
    Ok(parts.join(" "))
}

/// Whether a term is empty or only white space. An empty string is a substring of every field
/// (RFC 9051 §6.4.4), so a criterion holding one matches everything and is left out, which a
/// server that reads it otherwise (some match nothing) cannot make a search disagree about.
fn blank(term: &str) -> bool {
    term.trim().is_empty()
}

fn refused(ability: &str) -> ProviderError {
    ProviderError::new(
        FailureClass::InvalidState,
        format!("a server search has no way to state {ability}"),
    )
}

/// `a`, `OR a b`, `OR a OR b c`: the criteria as alternatives; none for none.
fn any_of(mut each: Vec<String>) -> Option<String> {
    let mut joined = each.pop()?;
    while let Some(next) = each.pop() {
        joined = format!("OR {next} {joined}");
    }
    Some(joined)
}

/// The criterion for one keyword: the system flag where the keyword is one of the four IMAP
/// has, else `KEYWORD <atom>`.
fn keyword(value: &str) -> ProviderResult<String> {
    let keyword =
        Keyword::new(value).map_err(|_| refused("a keyword that is not an IMAP flag atom"))?;
    Ok(match keyword.as_system() {
        Some(SystemKeyword::Seen) => "SEEN".to_owned(),
        Some(SystemKeyword::Flagged) => "FLAGGED".to_owned(),
        Some(SystemKeyword::Answered) => "ANSWERED".to_owned(),
        Some(SystemKeyword::Draft) => "DRAFT".to_owned(),
        _ => format!("KEYWORD {}", keyword.as_str()),
    })
}

fn day(date: engine_core::time::CalendarDate) -> ProviderResult<String> {
    let month = time::Month::try_from(date.month()).map_err(|_| refused("that date"))?;
    let date = time::Date::from_calendar_date(date.year(), month, date.day())
        .map_err(|_| refused("that date"))?;
    Ok(format_imap_date(date))
}

/// `value` as one IMAP string: quoted when every byte is printable ASCII, else a `{n+}` literal.
fn string(value: &str, literals: Literals) -> ProviderResult<String> {
    if value.contains('\0') {
        return Err(refused("a search term holding a NUL"));
    }
    if value.bytes().all(|byte| (0x20..0x7f).contains(&byte)) {
        return Ok(quote(value));
    }
    if literals == Literals::Minus && value.len() > Literals::MINUS_MAX {
        return Err(refused(
            "a search term over 4096 bytes that needs a literal",
        ));
    }
    Ok(format!("{{{}+}}\r\n{value}", value.len()))
}

#[cfg(test)]
#[path = "search_criteria_tests.rs"]
mod tests;
