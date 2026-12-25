//! HTML as text, the engine's own rendering ([`html_to_text`]).

use mail_parser::decoders::html::add_html_token;

#[path = "html_text_scan.rs"]
mod scan;

/// Elements whose start and end each end a line.
const BLOCKS: &[&str] = &[
    "address",
    "article",
    "aside",
    "blockquote",
    "body",
    "caption",
    "center",
    "dd",
    "details",
    "dialog",
    "dir",
    "div",
    "dl",
    "dt",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hgroup",
    "hr",
    "html",
    "legend",
    "li",
    "main",
    "menu",
    "nav",
    "ol",
    "p",
    "pre",
    "section",
    "summary",
    "table",
    "tbody",
    "tfoot",
    "thead",
    "tr",
    "ul",
];

/// Elements whose content is raw text that is never shown: it runs to their end tag, whatever
/// it holds.
const RAW_HIDDEN: &[&str] = &["script", "style", "title"];

/// Elements whose white space is kept: each line break a line, each space a space.
const PREFORMATTED: &[&str] = &["listing", "pre", "textarea"];

/// Start tags a document's head holds; any other start tag, or text, ends the head.
const HEAD: &[&str] = &[
    "base", "basefont", "bgsound", "link", "meta", "noscript", "script", "style", "template",
    "title",
];

/// Where the reader is with the document's head: `<head>` opens one only before the body's
/// content, and the head ends at its end tag, at a start tag a head does not hold, or at text.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Head {
    Before,
    In,
    After,
}

/// Keeps one white space byte of preformatted text; `next` is the byte after it, so that the CR
/// of a CRLF leaves the break to its LF.
fn keep_white_space(text: &mut Text, byte: u8, next: Option<u8>) {
    match byte {
        b'\n' => text.hard_break(),
        b'\r' if next != Some(b'\n') => text.hard_break(),
        b'\r' => {}
        b'\t' => text.literal("\t"),
        _ => text.literal(" "),
    }
}

/// Where the document's head stands once the tag `name` has been read; `close` for an end tag.
fn head_after_tag(head: Head, name: &str, close: bool) -> Head {
    match (name, close, head) {
        ("head", false, Head::Before) => Head::In,
        // The head's end tag, or one a parser lets end it.
        ("head" | "body" | "html" | "br", true, Head::In) => Head::After,
        ("head", ..) | ("html", false, _) => head,
        (_, false, Head::Before | Head::In) if !HEAD.contains(&name) => Head::After,
        _ => head,
    }
}

/// `html` as text: what a reader sees of it, as lines.
///
/// Tags are removed, entities decoded and white space collapsed. A block element (`<p>`, `<div>`,
/// `<li>`, a heading, a table row, `<blockquote>`, `<hr>` and the like) starts and ends a line;
/// `<br>` breaks one, so an empty line is a `<br>` on a line of its own, as a rich editor writes
/// it (`<div><br></div>`). A table cell is set off by a space. Inside `<pre>`, `<listing>` and
/// `<textarea>` every line break and space is kept, but for one line break right after the start
/// tag. The content of the head, `<title>`, `<style>`, `<script>` and `<template>` is left out, as
/// are comments. The text has no blank line first or last and never two in a row (a line of
/// spaces and no-break spaces, Outlook's `<p>&nbsp;</p>`, is blank), no space or no-break space at
/// either end of a line outside preformatted text, and no NUL or CR: a NUL becomes U+FFFD, as an
/// HTML parser reads it, and a CR is white space.
#[must_use]
pub fn html_to_text(html: &str) -> String {
    let bytes = html.as_bytes();
    let mut text = Text::default();
    let (mut head, mut templates, mut pre) = (Head::Before, 0usize, 0usize);
    let mut pos = 0;
    while pos < bytes.len() {
        match bytes[pos] {
            b'<' => {
                if let Some(end) = scan::skipped(html, pos) {
                    pos = end;
                    continue;
                }
                let Some(tag) = scan::Tag::read(html, pos) else {
                    if shows(&mut head, templates) {
                        text.word("<");
                    }
                    pos += 1;
                    continue;
                };
                pos = tag.end;
                let name = tag.name.as_str();
                if name == "template" {
                    templates = if tag.close {
                        templates.saturating_sub(1)
                    } else {
                        templates + 1
                    };
                    continue;
                }
                if RAW_HIDDEN.contains(&name) && !tag.close {
                    pos = scan::raw_end(html, pos, name);
                    continue;
                }
                if templates > 0 {
                    continue;
                }
                head = head_after_tag(head, name, tag.close);
                if head == Head::In {
                    continue;
                }
                if PREFORMATTED.contains(&name) {
                    if tag.close {
                        pre = pre.saturating_sub(1);
                    } else {
                        pre += 1;
                        // A line break right after the start tag is not part of the content.
                        if bytes[pos..].starts_with(b"\r\n") {
                            pos += 2;
                        } else if bytes[pos..].starts_with(b"\n") {
                            pos += 1;
                        }
                    }
                    if name != "textarea" {
                        text.soft_break();
                    }
                    text.pre = pre > 0;
                    continue;
                }
                match name {
                    "br" => text.hard_break(),
                    "td" | "th" => text.space(),
                    name if BLOCKS.contains(&name) => text.soft_break(),
                    _ => {}
                }
            }
            byte @ (b' ' | b'\t' | b'\n' | b'\r' | b'\x0c') => {
                pos += 1;
                if pre == 0 {
                    text.space();
                } else if head != Head::In && templates == 0 {
                    keep_white_space(&mut text, byte, bytes.get(pos).copied());
                }
            }
            b'&' => {
                let token = scan::entity(html, pos);
                pos += token.len();
                let mut decoded = String::new();
                add_html_token(&mut decoded, token.as_bytes(), false);
                let blank = decoded
                    .chars()
                    .all(|ch| matches!(ch, ' ' | '\t' | '\n' | '\r' | '\x0c'));
                if blank && pre == 0 {
                    text.space();
                } else if blank {
                    if head != Head::In && templates == 0 {
                        text.literal(" ");
                    }
                } else if shows(&mut head, templates) {
                    text.word(&decoded);
                }
            }
            _ => {
                let run = bytes[pos..]
                    .iter()
                    .position(|byte| {
                        matches!(byte, b'<' | b'&' | b' ' | b'\t' | b'\n' | b'\r' | b'\x0c')
                    })
                    .unwrap_or(bytes.len() - pos);
                if shows(&mut head, templates) {
                    text.word(&html[pos..pos + run]);
                }
                pos += run;
            }
        }
    }
    text.finish()
}

/// Whether text here is shown: not inside a template. Text ends a head, as a parser reads it.
fn shows(head: &mut Head, templates: usize) -> bool {
    if templates > 0 {
        return false;
    }
    *head = Head::After;
    true
}

/// The text as it is built: the lines so far, the one being written and whether it holds
/// preformatted text, whether white space waits before the next word, and whether the reader is
/// inside preformatted text.
#[derive(Default)]
struct Text {
    lines: Vec<(String, bool)>,
    current: String,
    current_pre: bool,
    space: bool,
    pre: bool,
}

impl Text {
    fn word(&mut self, word: &str) {
        if self.space && !self.current.is_empty() {
            self.current.push(' ');
        }
        self.literal(word);
    }

    /// `text` as it is, preformatted white space included.
    fn literal(&mut self, text: &str) {
        self.space = false;
        self.current_pre |= self.pre;
        self.current.extend(text.chars().map(|ch| match ch {
            '\0' => char::REPLACEMENT_CHARACTER,
            '\r' => ' ',
            other => other,
        }));
    }

    fn space(&mut self) {
        self.space = true;
    }

    /// A line ends here unless one just did.
    fn soft_break(&mut self) {
        if self.current.is_empty() {
            self.space = false;
        } else {
            self.hard_break();
        }
    }

    /// A line ends here, an empty one where one just did.
    fn hard_break(&mut self) {
        let line = std::mem::take(&mut self.current);
        self.lines
            .push((line, std::mem::take(&mut self.current_pre)));
        self.space = false;
    }

    /// The lines, trimmed ([`html_to_text`]), with no blank line first or last and never two in a
    /// row.
    fn finish(mut self) -> String {
        self.hard_break();
        let mut text = String::new();
        let mut blank = false;
        for (line, pre) in &self.lines {
            let line = if *pre {
                line.trim_end_matches([' ', '\t', '\u{a0}'])
            } else {
                line.trim_matches([' ', '\u{a0}'])
            };
            if line.trim_start_matches([' ', '\t', '\u{a0}']).is_empty() {
                blank = !text.is_empty();
                continue;
            }
            if !text.is_empty() {
                text.push_str(if blank { "\n\n" } else { "\n" });
            }
            blank = false;
            text.push_str(line);
        }
        text
    }
}

#[cfg(test)]
#[path = "html_text_tests.rs"]
mod tests;
