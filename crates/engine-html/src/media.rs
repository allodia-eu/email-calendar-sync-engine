//! Inert HTML without media ([`sanitize_inert_without_media`]): for text where pictures are not
//! allowed.

use std::{borrow::Cow, sync::OnceLock};

use ammonia::Builder;
use cssparser::{ParseError, Parser, Token};

use crate::sanitize;

/// Media elements dropped together with everything they hold: a fallback text or the `<img>`
/// inside a `<picture>` is part of the medium, not text of its own.
const WITH_CONTENT: [&str; 6] = ["audio", "embed", "map", "object", "picture", "video"];

/// Media elements dropped where they stand: void elements, and an `<area>` outside a `<map>`.
const ALONE: [&str; 4] = ["area", "img", "source", "track"];

/// CSS functions whose argument is something to load, as a `url(…)` or as a string
/// (`image-set("a.png" 1x)`).
const LOADING_FUNCTIONS: [&str; 9] = [
    "url",
    "src",
    "image",
    "image-set",
    "-webkit-image-set",
    "cross-fade",
    "-webkit-cross-fade",
    "element",
    "-moz-element",
];

/// [`sanitize_inert`](crate::sanitize_inert), with no media left: for HTML where pictures are not
/// allowed, such as an automatic reply.
///
/// Besides what the inert allowlist removes, it drops `<img>`, `<picture>`, `<source>`,
/// `<video>`, `<audio>`, `<track>`, `<object>`, `<embed>`, `<map>` and `<area>`, the elements
/// that hold content together with that content; and, in a `style` attribute and a `<style>`
/// block alike, every CSS comment and every declaration or rule that loads something (a `url(…)`,
/// escaped or not, an image set, a cross-fade, an `@import`). It errs towards removing: a reader
/// less strict than the CSS grammar may read a load where cssparser reads none, so an item goes
/// too whose raw text, strings and comments included, holds `url`, `image`, `src`, `@import`,
/// `progid`, `behavior`, `expression`, a character reference or an escape, and a rule nested
/// deeper than the walk follows goes whole. A `style` attribute left with no declaration goes.
/// Everything else is as [`sanitize_inert`](crate::sanitize_inert) leaves it.
#[must_use]
pub fn sanitize_inert_without_media(html: &str) -> String {
    let cleaned = sanitizer().clean(html).to_string();
    style_blocks_without_loads(&cleaned)
}

fn sanitizer() -> &'static Builder<'static> {
    static SANITIZER: OnceLock<Builder<'static>> = OnceLock::new();
    SANITIZER.get_or_init(|| {
        let mut builder = sanitize::builder();
        builder
            .rm_tags(ALONE)
            .rm_tags(WITH_CONTENT)
            .add_clean_content_tags(WITH_CONTENT)
            .attribute_filter(|element, attribute, value| {
                let value = sanitize::link_filter(element, attribute, value)?;
                if attribute != "style" {
                    return Some(Cow::Borrowed(value));
                }
                match without_loads(value) {
                    None => Some(Cow::Borrowed(value)),
                    Some(left) if left.trim().is_empty() => None,
                    Some(left) => Some(Cow::Owned(left.trim().to_owned())),
                }
            });
        builder
    })
}

/// `html` (the sanitiser's own serialisation) with each `<style>` block's loading declarations
/// removed. Outside a `<style>` block's text a `<style` is always a tag there: the serialiser
/// escapes every `<` in text and attribute values (pinned by a test).
fn style_blocks_without_loads(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(open) = rest.find("<style") {
        let Some(body) = rest[open..].find('>').map(|at| open + at + 1) else {
            break;
        };
        let close = rest[body..]
            .find("</style>")
            .map_or(rest.len(), |at| body + at);
        out.push_str(&rest[..body]);
        let sheet = &rest[body..close];
        out.push_str(&without_loads(sheet).unwrap_or_else(|| sheet.to_owned()));
        rest = &rest[close..];
        if let Some(after) = rest.strip_prefix("</style>") {
            out.push_str("</style>");
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// How deep the walk follows nested blocks: below cssparser's own limit, which would end a block
/// early and shift what follows. A rule nested deeper goes whole.
const DEPTH: usize = 32;

/// Words that mark an item as one that may load something, matched in its raw text, strings and
/// comments included, in any ASCII case, for a reader that tokenises CSS less strictly than
/// cssparser: a load, an image, an `@import`, an old Internet Explorer filter or behaviour, a
/// character reference a careless reader would decode in a `<style>` block, and an escape.
const SUSPECT: [&str; 9] = [
    "url",
    "image",
    "src",
    "@import",
    "progid",
    "behavior",
    "expression",
    "&#",
    "\\",
];

/// `css` (a sheet or a declaration list) without its comments and the items that may load
/// something, or `None` where it holds neither.
fn without_loads(css: &str) -> Option<String> {
    let mut parser = Parser::new(css);
    let mut removed = Vec::new();
    items(&mut parser, css, 0, &mut removed);
    if removed.is_empty() {
        return None;
    }
    removed.sort_unstable();
    let mut out = String::with_capacity(css.len());
    let mut at = 0;
    for (start, end) in removed {
        if start > at {
            out.push_str(&css[at..start]);
        }
        at = at.max(end);
    }
    out.push_str(&css[at..]);
    Some(out)
}

/// Whether `text` holds a [`SUSPECT`] word.
fn suspect(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    SUSPECT.iter().any(|word| lower.contains(word))
}

/// Whether `text` ends in what a `;` would close as an HTML character reference: `&#117`,
/// `&#x75`, `&lpar`.
fn ends_reference(text: &str) -> bool {
    let Some(amp) = text.rfind('&') else {
        return false;
    };
    let name = &text[amp + 1..];
    let digits = name
        .strip_prefix("#x")
        .or_else(|| name.strip_prefix("#X"))
        .map(|hex| !hex.is_empty() && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .or_else(|| {
            name.strip_prefix('#')
                .map(|dec| !dec.is_empty() && dec.bytes().all(|byte| byte.is_ascii_digit()))
        });
    digits.unwrap_or_else(|| {
        name.bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_alphabetic())
            && name.bytes().all(|byte| byte.is_ascii_alphanumeric())
    })
}

/// Walks a list of rules or declarations, each ending at a `;`, at a `{…}` block, or at the end of
/// the list, and records the byte range of each comment and of each item that may load something.
/// A block is walked as a list of its own. Returns whether a block in the list is nested deeper
/// than [`DEPTH`], which takes the rule holding it whole.
fn items(p: &mut Parser, css: &str, depth: usize, removed: &mut Vec<(usize, usize)>) -> bool {
    let mut start = p.position().byte_index();
    let mut loads = false;
    let mut too_deep = false;
    loop {
        let token_start = p.position().byte_index();
        let Ok(token) = p.next_including_whitespace_and_comments() else {
            break;
        };
        match token.clone() {
            Token::Comment(_) => removed.push((token_start, p.position().byte_index())),
            // The `;` of a character reference (`&#117;`) ends nothing: to a reader that decodes
            // it, the item runs on.
            Token::Semicolon if ends_reference(&css[start..token_start]) => {}
            Token::Semicolon => {
                let end = p.position().byte_index();
                if loads || suspect(&css[start..end]) {
                    removed.push((start, end));
                }
                (start, loads) = (end, false);
            }
            Token::CurlyBracketBlock => {
                let prelude_loads = loads || suspect(&css[start..token_start]);
                let mut inner = Vec::new();
                let deep = depth + 1 >= DEPTH
                    || p.parse_nested_block(|p| {
                        Ok::<_, ParseError<()>>(items(p, css, depth + 1, &mut inner))
                    })
                    .unwrap_or(true);
                if depth + 1 >= DEPTH {
                    // Consumed by the tokenizer, which counts no depth.
                    let _ = p.parse_nested_block(|_| Ok::<_, ParseError<()>>(()));
                }
                let end = p.position().byte_index();
                if deep && depth > 0 {
                    too_deep = true;
                } else if prelude_loads || deep {
                    removed.push((start, end));
                } else {
                    removed.append(&mut inner);
                }
                (start, loads) = (end, false);
            }
            Token::UnquotedUrl(_) | Token::BadUrl(_) => loads = true,
            Token::AtKeyword(name) if name.eq_ignore_ascii_case("import") => loads = true,
            Token::Function(name) => {
                let named = LOADING_FUNCTIONS
                    .iter()
                    .any(|function| name.eq_ignore_ascii_case(function));
                loads |= nested_loads(p, depth, removed) | named;
            }
            Token::ParenthesisBlock | Token::SquareBracketBlock => {
                loads |= nested_loads(p, depth, removed);
            }
            _ => {}
        }
    }
    let end = p.position().byte_index();
    if (loads || suspect(&css[start..end])) && start < end {
        removed.push((start, end));
    }
    too_deep
}

/// Whether the block just opened may load something, recording its comments; one nested deeper
/// than [`DEPTH`] counts as loading.
fn nested_loads(p: &mut Parser, depth: usize, removed: &mut Vec<(usize, usize)>) -> bool {
    if depth + 1 >= DEPTH {
        let _ = p.parse_nested_block(|_| Ok::<_, ParseError<()>>(()));
        return true;
    }
    p.parse_nested_block(|p| {
        let mut loads = false;
        loop {
            let token_start = p.position().byte_index();
            let Ok(token) = p.next_including_whitespace_and_comments() else {
                break;
            };
            match token.clone() {
                Token::Comment(_) => removed.push((token_start, p.position().byte_index())),
                Token::UnquotedUrl(_) | Token::BadUrl(_) => loads = true,
                Token::Function(name) => {
                    loads |= nested_loads(p, depth + 1, removed)
                        | LOADING_FUNCTIONS
                            .iter()
                            .any(|function| name.eq_ignore_ascii_case(function));
                }
                Token::ParenthesisBlock | Token::SquareBracketBlock | Token::CurlyBracketBlock => {
                    loads |= nested_loads(p, depth + 1, removed);
                }
                _ => {}
            }
        }
        Ok::<_, ParseError<()>>(loads)
    })
    .unwrap_or(true)
}

#[cfg(test)]
#[path = "media_tests.rs"]
mod tests;
