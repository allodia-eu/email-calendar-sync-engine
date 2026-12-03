//! The path rules of the canonical form: reading and writing one segment, and the whole path.
//!
//! Nothing here knows an origin, so nothing here uses `url`: a store migration re-keys stored ids
//! with [`respell`](super::DavHref::respell) alone.

use sha2::{Digest, Sha256};

use super::DavHrefError;

/// The longest name a minted href carries verbatim, in bytes: with `.ics` or `.vcf` that
/// is 255, the longest name a server with a 255-byte name column (Nextcloud on PostgreSQL) stored.
const MAX_VERBATIM_NAME: usize = 251;

/// Whether `byte` is written as itself: RFC 3986 `unreserved`, and `@ : ( )`, the `pchar`s that
/// the servers list as sent (`docs/design/canonical-dav-hrefs.md`).
const fn is_literal(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'@' | b':' | b'(' | b')')
}

/// The value of one hex digit of either case. `u8::from_str_radix` would also take a leading
/// `+`, which no escape allows.
pub(super) const fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// The upper-case hex digit of a nibble.
const fn hex_upper(nibble: u8) -> char {
    (b"0123456789ABCDEF"[(nibble & 0x0f) as usize]) as char
}

/// The bytes one raw segment names: `%` and two hex digits (either case) is that byte, every
/// other `%` is a literal `%`, and every other byte is itself.
pub(super) fn read_segment(segment: &str) -> Vec<u8> {
    let bytes = segment.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let escaped = match (bytes[at], bytes.get(at + 1), bytes.get(at + 2)) {
            (b'%', Some(&high), Some(&low)) => hex_value(high)
                .zip(hex_value(low))
                .map(|(high, low)| (high << 4) | low),
            _ => None,
        };
        if let Some(byte) = escaped {
            out.push(byte);
            at += 3;
        } else {
            out.push(bytes[at]);
            at += 1;
        }
    }
    out
}

/// Appends `bytes` as one canonical segment: literal bytes as themselves, every other byte as
/// `%` and two upper-case hex digits.
pub(super) fn write_segment(bytes: &[u8], out: &mut String) {
    for &byte in bytes {
        if is_literal(byte) {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(hex_upper(byte >> 4));
            out.push(hex_upper(byte & 0x0f));
        }
    }
}

/// Whether `byte` may stand in a minted name: RFC 3986 `unreserved`, `@` and `:`. A name of these
/// needs no escape, and every server surveyed stores, lists and serves it as sent. An escaped name
/// is not safe: iCloud's CardDAV stores it decoded and never serves it again, and Google's calendar
/// stores `%20` as `+`. Nor are `( )`, which Yahoo's CardDAV drops (`docs/spec-deviations.md`).
const fn is_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'@' | b':')
}

/// The name a new object with `uid` is stored under, without its extension: the `UID` itself when
/// every byte is a [name byte](is_name_byte) and it is at most [`MAX_VERBATIM_NAME`] bytes long,
/// and `sha256-` and the hex SHA-256 of the `UID` otherwise.
pub(super) fn minted_name(uid: &[u8]) -> String {
    if uid.len() <= MAX_VERBATIM_NAME
        && uid.iter().all(|&byte| is_name_byte(byte))
        && let Ok(name) = core::str::from_utf8(uid)
    {
        return name.to_owned();
    }
    let mut hashed = String::from("sha256-");
    for byte in Sha256::digest(uid) {
        hashed.push(char::from_digit(u32::from(byte >> 4), 16).unwrap_or('0'));
        hashed.push(char::from_digit(u32::from(byte & 0x0f), 16).unwrap_or('0'));
    }
    hashed
}

/// Refuses a query and a fragment anywhere in `raw`, and a raw U+FFFD (the body reached the
/// parser through a lossy decode, so it marks a byte that was not UTF-8).
pub(super) fn check_markers(raw: &str) -> Result<(), DavHrefError> {
    if raw.is_empty() {
        return Err(DavHrefError::Empty);
    }
    if raw.contains('?') {
        return Err(DavHrefError::Query);
    }
    if raw.contains('#') {
        return Err(DavHrefError::Fragment);
    }
    if raw.contains('\u{fffd}') {
        return Err(DavHrefError::ReplacementCharacter);
    }
    Ok(())
}

/// Splits `raw` into the `scheme://authority` it opens with, verbatim, and the path after it
/// (possibly empty). `None` unless the scheme is `http` or `https`, in either case.
pub(super) fn split_absolute(raw: &str) -> Option<(&str, &str)> {
    let scheme_end = ["http://", "https://"]
        .iter()
        .find(|scheme| {
            raw.get(..scheme.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(scheme))
        })?
        .len();
    let rest = &raw[scheme_end..];
    let path_at = rest.find('/').unwrap_or(rest.len());
    Some(raw.split_at(scheme_end + path_at))
}

/// The canonical form of `path`, one leading `/` and every segment read and written again. The
/// trailing slash stays as it is.
///
/// # Errors
///
/// [`DavHrefError::NotAbsolute`] for a path without a leading `/`, [`DavHrefError::NetworkPath`]
/// for `//`, and [`DavHrefError::DotSegment`] for a segment that reads to `.` or `..`.
pub(super) fn canonical_path(path: &str) -> Result<String, DavHrefError> {
    let Some(rest) = path.strip_prefix('/') else {
        return Err(DavHrefError::NotAbsolute);
    };
    if rest.starts_with('/') {
        return Err(DavHrefError::NetworkPath);
    }
    let mut out = String::with_capacity(path.len());
    for segment in rest.split('/') {
        let bytes = read_segment(segment);
        if bytes == b"." || bytes == b".." {
            return Err(DavHrefError::DotSegment);
        }
        out.push('/');
        write_segment(&bytes, &mut out);
    }
    Ok(out)
}
