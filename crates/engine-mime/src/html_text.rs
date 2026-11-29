//! HTML as text, the engine's own rendering ([`html_to_text`]).

use mail_parser::decoders::html::add_html_token;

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

/// The longest entity read as one (`&CounterClockwiseContourIntegral;` is 33 bytes).
const ENTITY: usize = 40;

/// `html` as text: what a reader sees of it, as lines.
///
/// Tags are removed, entities decoded and white space collapsed. A block element (`<p>`, `<div>`,
/// `<li>`, a heading, a table row, `<blockquote>`, `<hr>` and the like) starts and ends a line;
/// `<br>` breaks one, so an empty line is a `<br>` on a line of its own, as a rich editor writes
/// it (`<div><br></div>`). A table cell is set off by a space. The content of `<head>`, `<title>`,
/// `<style>`, `<script>` and `<template>` is left out, as are comments. The text has no blank line
/// first or last, never two in a row, no space at either end of a line, and no NUL or CR: a NUL
/// becomes U+FFFD, as an HTML parser reads it, and a CR is white space.
#[must_use]
pub fn html_to_text(html: &str) -> String {
    let bytes = html.as_bytes();
    let mut text = Text::default();
    let (mut in_head, mut templates) = (false, 0usize);
    let mut pos = 0;
    while pos < bytes.len() {
        let hidden = in_head || templates > 0;
        match bytes[pos] {
            b'<' => {
                if let Some(end) = skipped(html, pos) {
                    pos = end;
                    continue;
                }
                let Some(tag) = Tag::read(html, pos) else {
                    if !hidden {
                        text.word("<");
                    }
                    pos += 1;
                    continue;
                };
                pos = tag.end;
                match tag.name.as_str() {
                    "head" => in_head = !tag.close,
                    "body" if !tag.close => in_head = false,
                    "template" if tag.close => templates = templates.saturating_sub(1),
                    "template" => templates += 1,
                    name if RAW_HIDDEN.contains(&name) && !tag.close => {
                        pos = raw_end(html, pos, name);
                        continue;
                    }
                    _ => {}
                }
                if hidden || in_head || templates > 0 {
                    continue;
                }
                match tag.name.as_str() {
                    "br" => text.hard_break(),
                    "td" | "th" => text.space(),
                    name if BLOCKS.contains(&name) => text.soft_break(),
                    _ => {}
                }
            }
            b' ' | b'\t' | b'\n' | b'\r' | b'\x0c' => {
                text.space();
                pos += 1;
            }
            b'&' => {
                let token = entity(html, pos);
                if !hidden {
                    let mut decoded = String::new();
                    add_html_token(&mut decoded, token.as_bytes(), false);
                    if decoded
                        .chars()
                        .all(|ch| matches!(ch, ' ' | '\t' | '\n' | '\r' | '\x0c'))
                    {
                        text.space();
                    } else {
                        text.word(&decoded);
                    }
                }
                pos += token.len();
            }
            _ => {
                let run = bytes[pos..]
                    .iter()
                    .position(|byte| {
                        matches!(byte, b'<' | b'&' | b' ' | b'\t' | b'\n' | b'\r' | b'\x0c')
                    })
                    .unwrap_or(bytes.len() - pos);
                if !hidden {
                    text.word(&html[pos..pos + run]);
                }
                pos += run;
            }
        }
    }
    text.finish()
}

/// A tag: its name in lowercase, whether it closes, and where it ends (after its `>`).
struct Tag {
    name: String,
    close: bool,
    end: usize,
}

impl Tag {
    /// The tag at `start` (a `<`), or `None` where no name follows, which a browser reads as text.
    fn read(html: &str, start: usize) -> Option<Self> {
        let bytes = html.as_bytes();
        let close = bytes.get(start + 1) == Some(&b'/');
        let name_start = start + 1 + usize::from(close);
        if !bytes.get(name_start)?.is_ascii_alphabetic() {
            return None;
        }
        let name_len = bytes[name_start..]
            .iter()
            .position(|byte| !byte.is_ascii_alphanumeric() && *byte != b'-')
            .unwrap_or(bytes.len() - name_start);
        let name = html[name_start..name_start + name_len].to_ascii_lowercase();
        // The tag ends at the first `>` outside a quoted attribute value.
        let mut quote = None;
        let mut pos = name_start + name_len;
        while let Some(&byte) = bytes.get(pos) {
            match (quote, byte) {
                (None, b'"' | b'\'') => quote = Some(byte),
                (Some(open), _) if byte == open => quote = None,
                (None, b'>') => break,
                _ => {}
            }
            pos += 1;
        }
        Some(Self {
            name,
            close,
            end: (pos + 1).min(bytes.len()),
        })
    }
}

/// Where a comment, a `<!…>` declaration or a `<?…>` instruction at `start` ends, if one is there.
fn skipped(html: &str, start: usize) -> Option<usize> {
    let rest = &html[start..];
    if let Some(comment) = rest.strip_prefix("<!--") {
        let close = ["-->", "--!>"]
            .iter()
            .filter_map(|end| comment.find(end).map(|at| at + end.len()))
            .min()
            .unwrap_or(comment.len());
        return Some(start + 4 + close);
    }
    if rest.starts_with("<!") || rest.starts_with("<?") {
        return Some(rest.find('>').map_or(html.len(), |at| start + at + 1));
    }
    None
}

/// Where the raw text of `name`, starting at `from`, ends: after its end tag, or at the end.
fn raw_end(html: &str, from: usize, name: &str) -> usize {
    let lower = html[from..].to_ascii_lowercase();
    let mut at = 0;
    while let Some(found) = lower[at..].find("</") {
        let tag = at + found;
        if lower[tag + 2..].starts_with(name)
            && !lower[tag + 2 + name.len()..]
                .bytes()
                .next()
                .is_some_and(|byte| byte.is_ascii_alphanumeric())
        {
            return Tag::read(html, from + tag).map_or(html.len(), |tag| tag.end);
        }
        at = tag + 2;
    }
    html.len()
}

/// The entity token at `start` (a `&`): through its `;` where one closes a name or number
/// soon enough, else the `&` alone.
fn entity(html: &str, start: usize) -> &str {
    let bytes = html.as_bytes();
    let end = bytes[start + 1..]
        .iter()
        .take(ENTITY)
        .position(|byte| !byte.is_ascii_alphanumeric() && *byte != b'#')
        .map(|at| start + 1 + at);
    match end {
        Some(semicolon) if bytes[semicolon] == b';' && semicolon > start + 1 => {
            &html[start..=semicolon]
        }
        _ => &html[start..=start],
    }
}

/// The text as it is built: lines, and whether white space waits before the next word.
#[derive(Default)]
struct Text {
    out: String,
    space: bool,
}

impl Text {
    fn word(&mut self, word: &str) {
        if self.space && !self.out.is_empty() && !self.out.ends_with('\n') {
            self.out.push(' ');
        }
        self.space = false;
        self.out.extend(word.chars().map(|ch| match ch {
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
        if !self.out.is_empty() && !self.out.ends_with('\n') {
            self.out.push('\n');
        }
        self.space = false;
    }

    /// A line ends here, an empty one where one just did.
    fn hard_break(&mut self) {
        self.out.push('\n');
        self.space = false;
    }

    /// The lines, each without a space at either end, with no blank line first or last and
    /// never two in a row.
    fn finish(self) -> String {
        let mut text = String::with_capacity(self.out.len());
        let mut blank = false;
        for line in self.out.split('\n').map(|line| line.trim_matches(' ')) {
            if line.is_empty() {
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
