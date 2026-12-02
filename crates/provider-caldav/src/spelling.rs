//! The other spellings of a canonical href, for a read a server answers `404` or `400`.
//!
//! The canonical spelling writes `A-Za-z0-9-._~` and `@ : ( )` as themselves and every other byte
//! as `%XX`. Every server probed takes it, but one that does not leaves an object it lists
//! unreachable by the id the engine holds. A read has no effect, so it is asked again in the two
//! spellings a server could be keyed on: the **strict** one (RFC 3986 `unreserved` literal, every
//! other byte escaped) and the **literal** one (every `pchar` literal). Both name the same bytes.

use core::fmt::Write as _;

use engine_core::dav_href::DavHref;

/// Whether `byte` is an RFC 3986 `unreserved` character.
fn unreserved(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~')
}

/// Whether `byte` is a `pchar` other than a `%`: what the literal spelling writes as itself.
fn pchar(byte: u8) -> bool {
    unreserved(byte) || b"!$&'()*+,;=:@".contains(&byte)
}

/// `href` with its path written strictly: only `unreserved` bytes literal.
pub(crate) fn strict(href: &DavHref) -> String {
    respelled(href, unreserved)
}

/// `href` with its path written literally: every `pchar` as itself.
pub(crate) fn literal(href: &DavHref) -> String {
    respelled(href, pchar)
}

/// `href` with each path byte written literally where `plain` says so and as `%XX` otherwise. A
/// `/` and a `%` that were escaped stay escaped, as does every non-ASCII byte: the three have no
/// literal spelling inside a segment.
fn respelled(href: &DavHref, plain: fn(u8) -> bool) -> String {
    let text = href.as_str();
    let path_at = if text.starts_with('/') {
        0
    } else {
        text.find("://")
            .and_then(|scheme| text[scheme + 3..].find('/').map(|slash| scheme + 3 + slash))
            .unwrap_or(text.len())
    };
    let (origin, path) = text.split_at(path_at);
    let bytes = path.as_bytes();
    let mut out = String::with_capacity(text.len());
    out.push_str(origin);
    let mut at = 0;
    while at < bytes.len() {
        let byte = bytes[at];
        // A canonical path holds only whole upper-case escapes; each digit is checked, since
        // `from_str_radix` would read `+f` as a number.
        let escaped = (byte == b'%')
            .then(|| bytes.get(at + 1..at + 3))
            .flatten()
            .filter(|pair| pair.iter().all(u8::is_ascii_hexdigit))
            .and_then(|pair| core::str::from_utf8(pair).ok())
            .and_then(|pair| u8::from_str_radix(pair, 16).ok());
        let (value, width) = match escaped {
            Some(value) => (value, 3),
            None => (byte, 1),
        };
        if value != b'%' && value != b'/' && value.is_ascii() && plain(value) {
            out.push(char::from(value));
        } else if byte == b'/' {
            out.push('/');
        } else {
            let _ = write!(out, "%{value:02X}");
        }
        at += width;
    }
    out
}

#[cfg(test)]
mod tests {
    use engine_core::dav_href::{DavHref, HrefContext};

    use super::{literal, strict};

    fn member(raw: &str) -> DavHref {
        DavHref::member(raw, &HrefContext::unbound()).unwrap()
    }

    /// The canonical spelling writes `@` and `(` literal; the strict one escapes them, and the
    /// literal one leaves the sub-delimiters the canonical form escapes as themselves. Reverting
    /// either function to the canonical text fails this.
    #[test]
    fn each_spelling_names_the_same_bytes_its_own_way() {
        let href = member("/dav/cal/carol@test.local/work/a+b=(c)%2F%25%C3%A9.ics");
        assert_eq!(
            href.as_str(),
            "/dav/cal/carol@test.local/work/a%2Bb%3D(c)%2F%25%C3%A9.ics"
        );
        assert_eq!(
            strict(&href),
            "/dav/cal/carol%40test.local/work/a%2Bb%3D%28c%29%2F%25%C3%A9.ics"
        );
        assert_eq!(
            literal(&href),
            "/dav/cal/carol@test.local/work/a+b=(c)%2F%25%C3%A9.ics"
        );
    }

    #[test]
    fn an_absolute_href_keeps_its_origin() {
        let href = DavHref::member(
            "https://dav.example.net/cal/a+b.ics",
            &HrefContext::unbound(),
        )
        .unwrap();
        assert_eq!(strict(&href), "https://dav.example.net/cal/a%2Bb.ics");
        assert_eq!(literal(&href), "https://dav.example.net/cal/a+b.ics");
    }
}
