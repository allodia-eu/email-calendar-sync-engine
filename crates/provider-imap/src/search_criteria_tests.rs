//! What a query says to the server: one criterion per thing it states, and a refusal for
//! everything a server search cannot state.

#![allow(clippy::field_reassign_with_default, clippy::assert_is_empty)]

use engine_core::{error::FailureClass, time::CalendarDate};
use engine_search::{MailQuery, ScopedTerm, TextField};

use super::*;

fn plus(query: &MailQuery) -> String {
    criteria(query, Literals::Plus).unwrap()
}

fn terms(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

fn refusal(query: &MailQuery, literals: Literals) -> String {
    let err = criteria(query, literals).unwrap_err();
    assert_eq!(err.class(), FailureClass::InvalidState);
    err.to_string()
}

#[test]
fn an_empty_query_is_all() {
    assert_eq!(plus(&MailQuery::default()), "ALL");
}

#[test]
fn an_empty_term_matches_everything_so_adds_no_criterion() {
    let mut query = MailQuery::default();
    query.text.unscoped = terms(&["", "  "]);
    query.text.scoped.push(ScopedTerm {
        field: TextField::Subject,
        text: "\t".into(),
    });
    query.from = terms(&["", "a@example.com"]);
    query.to = terms(&[" "]);
    assert_eq!(plus(&query), "FROM \"a@example.com\"");
    query.from.clear();
    assert_eq!(plus(&query), "ALL");
}

#[test]
fn each_field_has_its_criterion() {
    let mut query = MailQuery::default();
    query.text.unscoped = terms(&["remin", "two words"]);
    query.text.scoped.push(ScopedTerm {
        field: TextField::Subject,
        text: "invoice".into(),
    });
    query.from = terms(&["a@example.com"]);
    query.to = terms(&["b@example.com"]);
    query.cc = terms(&["c@example.com"]);
    query.keyword = terms(&["$flagged"]);
    query.after = Some(CalendarDate::new(2026, 3, 1).unwrap());
    query.before = Some(CalendarDate::new(2026, 4, 18).unwrap());
    assert_eq!(
        plus(&query),
        "TEXT \"remin\" TEXT \"two words\" SUBJECT \"invoice\" FROM \"a@example.com\" \
         TO \"b@example.com\" CC \"c@example.com\" FLAGGED SINCE 1-Mar-2026 BEFORE 18-Apr-2026"
    );
}

#[test]
fn values_of_one_field_are_alternatives_nested_as_or() {
    let mut query = MailQuery::default();
    query.from = terms(&["a@example.com", "b@example.com", "c@example.com"]);
    assert_eq!(
        plus(&query),
        "OR FROM \"a@example.com\" OR FROM \"b@example.com\" FROM \"c@example.com\""
    );
    query.from = terms(&["a@example.com", "b@example.com"]);
    query.keyword = terms(&["$seen", "project-x"]);
    assert_eq!(
        plus(&query),
        "OR FROM \"a@example.com\" FROM \"b@example.com\" OR SEEN KEYWORD project-x"
    );
}

#[test]
fn a_keyword_is_a_system_flag_where_imap_has_one() {
    for (keyword, criterion) in [
        ("$seen", "SEEN"),
        ("$flagged", "FLAGGED"),
        ("$answered", "ANSWERED"),
        ("$draft", "DRAFT"),
        ("$Forwarded", "KEYWORD $forwarded"),
        ("Work", "KEYWORD work"),
    ] {
        let mut query = MailQuery::default();
        query.keyword = terms(&[keyword]);
        assert_eq!(plus(&query), criterion, "{keyword}");
    }
}

#[test]
fn a_keyword_that_is_not_an_atom_is_refused() {
    for keyword in ["has space", "a(b", "x\"y", "back\\slash", "", "caf\u{e9}"] {
        let mut query = MailQuery::default();
        query.keyword = terms(&[keyword]);
        assert!(
            refusal(&query, Literals::Plus).contains("keyword"),
            "{keyword:?}"
        );
    }
}

#[test]
fn what_a_server_cannot_state_is_refused_by_ability() {
    let mut attachment = MailQuery::default();
    attachment.has_attachment = Some(false);
    assert!(refusal(&attachment, Literals::Plus).contains("an attachment filter"));

    let mut location = MailQuery::default();
    location.text.scoped.push(ScopedTerm {
        field: TextField::Location,
        text: "room".into(),
    });
    assert!(refusal(&location, Literals::Plus).contains("a location filter"));

    let mut mailbox = MailQuery::default();
    mailbox.mailbox = terms(&["Archive"]);
    assert!(refusal(&mailbox, Literals::Plus).contains("mailbox or label"));
    let mut label = MailQuery::default();
    label.label = terms(&["work"]);
    assert!(refusal(&label, Literals::Plus).contains("mailbox or label"));
}

#[test]
fn a_refusal_names_no_provider() {
    let mut query = MailQuery::default();
    query.has_attachment = Some(true);
    let text = refusal(&query, Literals::Plus).to_lowercase();
    for name in ["imap", "dovecot", "stalwart", "gmail", "jmap"] {
        assert!(!text.contains(name), "{text}");
    }
}

#[test]
fn printable_ascii_is_quoted_and_escaped() {
    assert_eq!(string("plain", Literals::Plus).unwrap(), "\"plain\"");
    assert_eq!(
        string("say \"hi\" \\o/", Literals::Plus).unwrap(),
        "\"say \\\"hi\\\" \\\\o/\""
    );
    assert_eq!(string("", Literals::Plus).unwrap(), "\"\"");
}

#[test]
fn anything_else_is_a_non_synchronizing_literal_counted_in_bytes() {
    // `\u{dc}berweisung` is 12 bytes in 11 characters.
    assert_eq!(
        string("\u{dc}berweisung", Literals::Plus).unwrap(),
        "{12+}\r\n\u{dc}berweisung"
    );
    assert_eq!(
        string("\u{dc}berweisung", Literals::Minus).unwrap(),
        "{12+}\r\n\u{dc}berweisung"
    );
}

#[test]
fn a_term_with_a_line_break_stays_inside_its_literal() {
    // The server reads exactly the announced bytes as data, so the command in the term is a
    // search string, never a command.
    let hostile = "x\r\nA9 DELETE INBOX\r\n";
    let mut query = MailQuery::default();
    query.text.unscoped = terms(&[hostile]);
    let sent = plus(&query);
    let (head, rest) = sent.split_once("\r\n").unwrap();
    assert_eq!(head, format!("TEXT {{{}+}}", hostile.len()));
    assert_eq!(rest, hostile);
    // No other line break is outside the literal.
    assert_eq!(
        sent.matches("\r\n").count(),
        1 + hostile.matches("\r\n").count()
    );
    // And a quoted string never carries one: a lone line feed or carriage return is a literal too.
    for term in ["a\nb", "a\rb"] {
        assert!(
            string(term, Literals::Plus)
                .unwrap()
                .starts_with("{3+}\r\n")
        );
    }
}

#[test]
fn a_nul_is_refused() {
    let mut query = MailQuery::default();
    query.text.unscoped = terms(&["a\0b"]);
    assert!(refusal(&query, Literals::Plus).contains("NUL"));
}

#[test]
fn literal_minus_stops_at_4096_bytes_and_literal_plus_does_not() {
    let at_cap = "\u{fc}".repeat(2048);
    assert!(string(&at_cap, Literals::Minus).is_ok());
    let over = format!("{at_cap}\u{fc}");
    let mut query = MailQuery::default();
    query.text.unscoped = vec![over.clone()];
    assert!(refusal(&query, Literals::Minus).contains("4096"));
    assert!(string(&over, Literals::Plus).is_ok());
    // A long quoted string is no literal, so the cap does not touch it.
    assert!(string(&"a".repeat(5000), Literals::Minus).is_ok());
}
