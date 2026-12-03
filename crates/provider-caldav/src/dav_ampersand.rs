//! An `&` a server failed to escape. iCloud's CardDAV lists a member whose name holds `&` with the
//! `&` raw (ICLOUD-1), which leaves the document not well-formed: one such contact would make the
//! whole address book unreadable. Every `&` outside a CDATA section that does not start a
//! well-formed reference (`&name;`, `&#9;`, `&#x9;`) is escaped before the document is parsed, so
//! it reads as the character sent.

use std::borrow::Cow;

const CDATA_OPEN: &str = "<![CDATA[";
const CDATA_CLOSE: &str = "]]>";

/// `xml` with every stray `&` written as `&amp;`; borrowed when it has none.
pub(crate) fn escape_stray_ampersands(xml: &str) -> Cow<'_, str> {
    if !xml.contains('&') {
        return Cow::Borrowed(xml);
    }
    let mut out = String::new();
    let mut copied = 0;
    let mut at = 0;
    while let Some(found) = xml[at..].find(['&', '<']) {
        let here = at + found;
        if xml[here..].starts_with(CDATA_OPEN) {
            at = xml[here..]
                .find(CDATA_CLOSE)
                .map_or(xml.len(), |end| here + end + CDATA_CLOSE.len());
            continue;
        }
        at = here + 1;
        if xml.as_bytes()[here] == b'&' && !starts_reference(&xml[at..]) {
            out.push_str(&xml[copied..at]);
            out.push_str("amp;");
            copied = at;
        }
    }
    if copied == 0 {
        return Cow::Borrowed(xml);
    }
    out.push_str(&xml[copied..]);
    Cow::Owned(out)
}

/// The longest reference body looked for, so a long body with many stray `&` is read in linear
/// time. The predefined entities and any character number are far shorter.
const MAX_REFERENCE: usize = 64;

/// Whether `rest`, the text after an `&`, is the rest of a well-formed reference: a name or a
/// decimal or hex character number, then `;`, within [`MAX_REFERENCE`] bytes.
fn starts_reference(rest: &str) -> bool {
    let Some(end) = rest
        .bytes()
        .take(MAX_REFERENCE + 1)
        .position(|byte| byte == b';')
    else {
        return false;
    };
    let body = &rest[..end];
    if let Some(number) = body.strip_prefix('#') {
        return match number.strip_prefix('x') {
            Some(hex) => !hex.is_empty() && hex.bytes().all(|byte| byte.is_ascii_hexdigit()),
            None => !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()),
        };
    }
    let mut bytes = body.bytes();
    bytes
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || matches!(first, b'_' | b':'))
        && bytes
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b':'))
}

#[cfg(test)]
mod tests {
    use super::escape_stray_ampersands;

    #[test]
    fn a_stray_ampersand_is_escaped_and_a_reference_is_kept() {
        for (sent, escaped) in [
            ("<h>R&D.vcf</h>", "<h>R&amp;D.vcf</h>"),
            ("<h>q!$&'*,;.vcf</h>", "<h>q!$&amp;'*,;.vcf</h>"),
            ("<h>a & b</h>", "<h>a &amp; b</h>"),
            ("<h>end&</h>", "<h>end&amp;</h>"),
            ("<h>&#;</h>", "<h>&amp;#;</h>"),
            ("<h>&#x;</h>", "<h>&amp;#x;</h>"),
            (
                "<h>&aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa;</h>",
                "<h>&amp;aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa;</h>",
            ),
        ] {
            assert_eq!(escape_stray_ampersands(sent), escaped, "{sent}");
        }
        for kept in [
            "<h>a&amp;b&lt;&#38;&#x26;&nbsp;</h>",
            "<d><![CDATA[a & b]]></d>",
            "<d><![CDATA[unclosed & ",
            "<h>plain</h>",
        ] {
            assert!(
                matches!(escape_stray_ampersands(kept), std::borrow::Cow::Borrowed(_)),
                "{kept}"
            );
        }
    }

    #[test]
    fn text_after_a_cdata_section_is_still_read() {
        assert_eq!(
            escape_stray_ampersands("<d><![CDATA[x & y]]></d><h>R&D</h>"),
            "<d><![CDATA[x & y]]></d><h>R&amp;D</h>"
        );
    }
}
