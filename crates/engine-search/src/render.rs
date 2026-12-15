//! Writing a [`MailQuery`] back as the textual DSL, so a host that builds a query from fields
//! (a search form) hands the person the same syntax they could have typed.
//!
//! `MailQuery::parse(&query.to_string())` gives `query` back, with two exceptions the DSL
//! cannot express: an empty value is left out (an operator needs one), and a
//! [`TextField::Location`] term, which has no mail operator, is written as free text. A value
//! holding a double quote is quoted, with `\"` for the quote and `\\` for a backslash.

use core::fmt;

use crate::query::{MailQuery, TextField};

impl fmt::Display for MailQuery {
    /// Free text first, then the operators in a fixed order: `subject from to cc mailbox label
    /// keyword after before has_attachment`. Terms are separated by one space.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut terms = Terms { f, first: true };
        for text in &self.text.unscoped {
            terms.free(text)?;
        }
        for term in &self.text.scoped {
            match term.field {
                TextField::Subject => terms.operator("subject", &term.text)?,
                TextField::Location => terms.free(&term.text)?,
            }
        }
        for (key, values) in [
            ("from", &self.from),
            ("to", &self.to),
            ("cc", &self.cc),
            ("mailbox", &self.mailbox),
            ("label", &self.label),
            ("keyword", &self.keyword),
        ] {
            for value in values {
                terms.operator(key, value)?;
            }
        }
        if let Some(after) = self.after {
            terms.operator("after", &after.to_string())?;
        }
        if let Some(before) = self.before {
            terms.operator("before", &before.to_string())?;
        }
        if let Some(has_attachment) = self.has_attachment {
            terms.operator(
                "has_attachment",
                if has_attachment { "true" } else { "false" },
            )?;
        }
        Ok(())
    }
}

/// `value` with each `"` and `\` backslash-escaped, for writing inside quotes.
fn escaped(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        if matches!(ch, '"' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// The terms written so far, and where to write the next.
struct Terms<'a, 'f> {
    f: &'a mut fmt::Formatter<'f>,
    first: bool,
}

impl Terms<'_, '_> {
    /// A free-text term. Quoted when it holds whitespace, which would split it, a colon, which
    /// could make it read as an operator, or a quote.
    fn free(&mut self, text: &str) -> fmt::Result {
        if text.is_empty() {
            return Ok(());
        }
        self.separate()?;
        if text.contains(|ch: char| ch.is_whitespace() || ch == ':' || ch == '"') {
            write!(self.f, "\"{}\"", escaped(text))
        } else {
            self.f.write_str(text)
        }
    }

    /// `key:value`, the value quoted when it holds whitespace or a quote.
    fn operator(&mut self, key: &str, value: &str) -> fmt::Result {
        if value.is_empty() {
            return Ok(());
        }
        self.separate()?;
        if value.contains(|ch: char| ch.is_whitespace() || ch == '"') {
            write!(self.f, "{key}:\"{}\"", escaped(value))
        } else {
            write!(self.f, "{key}:{value}")
        }
    }

    fn separate(&mut self) -> fmt::Result {
        if self.first {
            self.first = false;
            Ok(())
        } else {
            self.f.write_str(" ")
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::query::{MailQuery, ScopedTerm, TextField};

    fn round_trip(text: &str) {
        let query = MailQuery::parse(text).unwrap();
        let written = query.to_string();
        assert_eq!(
            MailQuery::parse(&written).unwrap(),
            query,
            "{text} → {written}"
        );
    }

    #[test]
    fn every_operator_round_trips() {
        round_trip(
            r#"invoice "q report" subject:"annual plan" subject:budget from:dennis from:"Eva Jansen"
               to:a@example.com cc:team mailbox:inbox label:work keyword:$flagged after:2026-01-01
               before:2026-12-31 has_attachment:false"#,
        );
    }

    #[test]
    fn writes_free_text_first_and_operators_in_a_fixed_order() {
        let query = MailQuery::parse("has_attachment:yes from:dennis invoice").unwrap();
        assert_eq!(query.to_string(), "invoice from:dennis has_attachment:true");
        assert_eq!(MailQuery::default().to_string(), "");
    }

    #[test]
    fn free_text_with_a_colon_stays_free_text() {
        let mut query = MailQuery::default();
        query.text.unscoped.push("from:x".to_owned());
        assert_eq!(query.to_string(), r#""from:x""#);
        assert_eq!(MailQuery::parse(&query.to_string()).unwrap(), query);
    }

    #[test]
    fn what_the_dsl_cannot_write_is_dropped() {
        let mut query = MailQuery::default();
        query.from.push(String::new());
        query.text.unscoped.push(String::new());
        query.text.scoped.push(ScopedTerm {
            field: TextField::Location,
            text: "Utrecht".to_owned(),
        });
        assert_eq!(query.to_string(), "Utrecht");
    }

    #[test]
    fn any_value_round_trips() {
        let values = [
            r#"say "hi""#,
            r#"""#,
            r#""""#,
            r"a\b",
            r"a\\b",
            r"a\nb c",
            r"C:\my dir\",
            r"ends with \",
            r#"back\"slash"#,
            r#"\""#,
            "two  spaces",
            " padded ",
            "tab\there",
            "from:x",
            "Zoë \"Ünï\" 日本語",
            "a:b",
            "x@example.com",
        ];
        for value in values {
            let mut query = MailQuery::default();
            query.text.unscoped.push(value.to_owned());
            query.text.scoped.push(ScopedTerm {
                field: TextField::Subject,
                text: value.to_owned(),
            });
            for list in [
                &mut query.from,
                &mut query.to,
                &mut query.cc,
                &mut query.mailbox,
                &mut query.label,
                &mut query.keyword,
            ] {
                list.push(value.to_owned());
            }
            query.after = Some("2026-01-02".parse().unwrap());
            query.before = Some("2026-12-31".parse().unwrap());
            query.has_attachment = Some(true);
            let written = query.to_string();
            assert_eq!(
                MailQuery::parse(&written).unwrap(),
                query,
                "{value:?} -> {written}"
            );
        }
    }

    #[test]
    fn a_quote_in_a_label_is_escaped_and_a_plain_backslash_is_not() {
        let mut query = MailQuery::default();
        query.label.push(r#"Q1 "big" deal"#.to_owned());
        query.from.push(r"dom\user".to_owned());
        assert_eq!(
            query.to_string(),
            r#"from:dom\user label:"Q1 \"big\" deal""#
        );
    }
}
