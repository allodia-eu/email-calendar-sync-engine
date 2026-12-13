//! Writing a [`MailQuery`] back as the textual DSL, so a host that builds a query from fields
//! (a search form) hands the person the same syntax they could have typed.
//!
//! `MailQuery::parse(&query.to_string())` gives `query` back, with three exceptions the DSL
//! cannot express: a double quote inside a value is dropped (the DSL has no escape), an empty
//! value is left out (an operator needs one), and a [`TextField::Location`] term, which has no
//! mail operator, is written as free text.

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

/// The terms written so far, and where to write the next.
struct Terms<'a, 'f> {
    f: &'a mut fmt::Formatter<'f>,
    first: bool,
}

impl Terms<'_, '_> {
    /// A free-text term. Quoted when it holds a space, which would split it, or a colon, which
    /// could make it read as an operator.
    fn free(&mut self, text: &str) -> fmt::Result {
        let text = text.replace('"', "");
        if text.is_empty() {
            return Ok(());
        }
        self.separate()?;
        if text.contains(|ch: char| ch.is_whitespace() || ch == ':') {
            write!(self.f, "\"{text}\"")
        } else {
            self.f.write_str(&text)
        }
    }

    /// `key:value`, the value quoted when it holds a space.
    fn operator(&mut self, key: &str, value: &str) -> fmt::Result {
        let value = value.replace('"', "");
        if value.is_empty() {
            return Ok(());
        }
        self.separate()?;
        if value.contains(char::is_whitespace) {
            write!(self.f, "{key}:\"{value}\"")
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
        query.from.push(r#"say "hi""#.to_owned());
        query.text.unscoped.push(r#""""#.to_owned());
        query.text.scoped.push(ScopedTerm {
            field: TextField::Location,
            text: "Utrecht".to_owned(),
        });
        assert_eq!(query.to_string(), r#"Utrecht from:"say hi""#);
    }
}
