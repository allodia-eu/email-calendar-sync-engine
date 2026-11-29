//! A text body and an HTML body as one MIME entity standing alone (RFC 2045 §2.4): the form a
//! body takes where a protocol holds it as one string, as Sieve's `vacation :mime` does (RFC 5230
//! §4.4). [`alternative_entity`] writes it and [`read_text_entity`] reads it back.

use std::fmt::Write as _;

use mail_parser::{HeaderName, MessageParser, MessagePart};

/// The boundary [`alternative_entity`] writes: `=_` never appears in a quoted-printable body.
const BOUNDARY: &str = "=_alternative";

/// The longest encoded line quoted-printable allows (RFC 2045 §6.7, rule 5).
const LINE: usize = 76;

/// The bodies [`read_text_entity`] read, each as decoded, line ends as the entity had them.
#[derive(Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct TextBodies {
    /// The `text/plain` part.
    pub text: Option<String>,
    /// The `text/html` part.
    pub html: Option<String>,
}

impl core::fmt::Debug for TextBodies {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("TextBodies")
            .field("text", &self.text.as_ref().map(String::len))
            .field("html", &self.html.as_ref().map(String::len))
            .finish()
    }
}

/// `text` and `html` as one `multipart/alternative` entity (RFC 2046 §5.1.4): a `text/plain`
/// and a `text/html` part, in that order, each UTF-8 and quoted-printable. Every line is ended by
/// a CRLF but the close delimiter's, which ends the entity; a line end in either body, LF or CRLF,
/// is written as a CRLF.
///
/// Quoted-printable keeps every line within 76 characters whatever the body (an editor's HTML is
/// often one long line), and it never holds `=_`, which the boundary starts with, so no body can
/// contain the boundary. The entity carries no `MIME-Version`: what sends it writes the message's
/// own.
#[must_use]
pub fn alternative_entity(text: &str, html: &str) -> String {
    let mut out = format!("Content-Type: multipart/alternative; boundary=\"{BOUNDARY}\"\r\n\r\n");
    for (subtype, body) in [("plain", text), ("html", html)] {
        let _ = write!(
            out,
            "--{BOUNDARY}\r\nContent-Type: text/{subtype}; charset=utf-8\r\n\
             Content-Transfer-Encoding: quoted-printable\r\n\r\n{}\r\n",
            quoted_printable(body)
        );
    }
    let _ = write!(out, "--{BOUNDARY}--");
    out
}

/// The bodies of `entity`, where it is a text and an HTML part as [`alternative_entity`] writes
/// them, or one text or HTML part alone; `None` where it holds anything the read would leave out:
/// any other structure; a header besides `Content-Type` (required on every part),
/// `Content-Transfer-Encoding` and, at the top, `MIME-Version` (a disposition, an id, a
/// language); a parameter besides `charset` (`format=flowed` changes what the text says); a
/// charset or transfer encoding that does not decode cleanly. A multipart's preamble and epilogue
/// are ignored, as RFC 2046 §5.1.1 has a reader ignore them.
#[must_use]
pub fn read_text_entity(entity: &str) -> Option<TextBodies> {
    let message = MessageParser::default().parse(entity.as_bytes())?;
    let root = message.root().root_part();
    let top = [HeaderName::MimeVersion];
    only_headers(&root, &top)?;
    let media = root.content_type()?;
    if !media.ctype().eq_ignore_ascii_case("multipart") {
        let (subtype, body) = leaf(&root, &top)?;
        return Some(if subtype == Subtype::Plain {
            TextBodies {
                text: Some(body),
                html: None,
            }
        } else {
            TextBodies {
                text: None,
                html: Some(body),
            }
        });
    }
    let alternative = media
        .subtype()
        .is_some_and(|subtype| subtype.eq_ignore_ascii_case("alternative"));
    let encoded = root.content_transfer_encoding().is_some_and(|encoding| {
        !["7bit", "8bit"].contains(&encoding.trim().to_ascii_lowercase().as_str())
    });
    if !alternative || encoded || !root.flags().is_empty() || attributes(&root, "boundary") {
        return None;
    }
    let mut children = root.children();
    let (Some(first), Some(second), None) = (children.next(), children.next(), children.next())
    else {
        return None;
    };
    match (leaf(&first, &[])?, leaf(&second, &[])?) {
        ((Subtype::Plain, text), (Subtype::Html, html)) => Some(TextBodies {
            text: Some(text),
            html: Some(html),
        }),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Subtype {
    Plain,
    Html,
}

/// A `text/plain` or `text/html` part's subtype and decoded text, where nothing of it is left
/// unread; `also`, the headers it may carry besides its own.
fn leaf(part: &MessagePart<'_>, also: &[HeaderName<'_>]) -> Option<(Subtype, String)> {
    only_headers(part, also)?;
    let media = part.content_type()?;
    let subtype = match media.subtype() {
        Some(sub)
            if media.ctype().eq_ignore_ascii_case("text") && sub.eq_ignore_ascii_case("plain") =>
        {
            Subtype::Plain
        }
        Some(sub)
            if media.ctype().eq_ignore_ascii_case("text") && sub.eq_ignore_ascii_case("html") =>
        {
            Subtype::Html
        }
        _ => return None,
    };
    if attributes(part, "charset") || !part.flags().is_empty() {
        return None;
    }
    let (text, problems) = part.text_checked()?;
    problems.is_empty().then(|| (subtype, text.into_owned()))
}

/// Whether `part`'s `Content-Type` carries a parameter other than `allowed`.
fn attributes(part: &MessagePart<'_>, allowed: &str) -> bool {
    part.content_type().is_some_and(|media| {
        media
            .attributes()
            .any(|(name, _)| !name.eq_ignore_ascii_case(allowed))
    })
}

/// `Some` where `part`'s headers are one `Content-Type`, at most one `Content-Transfer-Encoding`,
/// and at most one of each of `also`.
fn only_headers(part: &MessagePart<'_>, also: &[HeaderName<'_>]) -> Option<()> {
    let mut seen = Vec::new();
    for header in &part.headers() {
        let name = header.name();
        let allowed = matches!(
            name,
            HeaderName::ContentType | HeaderName::ContentTransferEncoding
        ) || also.contains(&name);
        if !allowed || seen.contains(&name) {
            return None;
        }
        seen.push(name);
    }
    seen.contains(&HeaderName::ContentType).then_some(())
}

/// `text` as a quoted-printable body (RFC 2045 §6.7): every line end a CRLF, `=` and every byte
/// outside printable ASCII escaped, as is a space or tab ending a line, and a line longer than
/// [`LINE`] broken softly between escapes.
fn quoted_printable(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 8);
    for (at, line) in text.replace("\r\n", "\n").split('\n').enumerate() {
        if at > 0 {
            out.push_str("\r\n");
        }
        let bytes = line.as_bytes();
        let mut width = 0;
        for (index, &byte) in bytes.iter().enumerate() {
            let last = index + 1 == bytes.len();
            let literal = matches!(byte, b'!'..=b'<' | b'>'..=b'~')
                || (matches!(byte, b' ' | b'\t') && !last);
            let piece = if literal { 1 } else { 3 };
            // Room for the piece and, unless it ends the line, the `=` of a soft break after it.
            if width + piece > if last { LINE } else { LINE - 1 } {
                out.push_str("=\r\n");
                width = 0;
            }
            if literal {
                out.push(char::from(byte));
            } else {
                let _ = write!(out, "={byte:02X}");
            }
            width += piece;
        }
    }
    out
}

#[cfg(test)]
#[path = "alternative_tests.rs"]
mod tests;
