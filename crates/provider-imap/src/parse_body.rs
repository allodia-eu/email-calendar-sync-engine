//! Pulling the raw `BODY[]` payload out of a `FETCH` response.
//!
//! Split from [`crate::parse`] because it works differently: the payload is arbitrary
//! RFC 5322 bytes rather than IMAP grammar, so this scans the `{n}` framing around it
//! instead of tokenizing. What the framing must prove is that the bytes belong to the
//! UID that was asked for.

use crate::error::{ImapError, ImapResult};

/// The raw `BODY[]` bytes for `expected_uid` from a `UID FETCH <uid> (BODY.PEEK[])` response
/// (RFC 9051 §7.5.2), or `None` if no line carries them: the caller treats that as an expunge.
///
/// A line for another UID (a server may send one unasked) never supplies the wrong message's
/// bytes.
///
/// # Errors
///
/// As [`parse_any_fetch_body`].
pub(crate) fn parse_fetch_body(
    untagged: &[Vec<u8>],
    expected_uid: u32,
) -> ImapResult<Option<Vec<u8>>> {
    for line in untagged {
        if let Some((uid, bytes)) = parse_any_fetch_body(line)?
            && uid == expected_uid
        {
            return Ok(Some(bytes));
        }
    }
    Ok(None)
}

/// The UID and `BODY[]` bytes one `FETCH` line carries, or `None` when it has no `BODY[]` or a
/// `NIL` one (a flag update the server piggybacked, or a body it does not give).
///
/// The `UID <n>` pair is framing, and framing sits on **both** sides of the payload: RFC 9051
/// orders no item of a `FETCH` response, and a `UID FETCH` obliges the server to return a UID
/// whether or not it was asked for, which a server that appends rather than prepends puts
/// after the literal. Proton Mail Bridge answers `* 1449 FETCH (BODY[] {65888}\r\n<payload>
/// UID 1449)`, so reading only the prefix finds no UID on any message and reports every body
/// as gone. The payload between them is never searched, so a message whose own bytes carry
/// "UID 7" cannot pass itself off as the framing that names it.
///
/// # Errors
///
/// [`ImapError::Protocol`] for a body that is there and cannot be read, or that names no message.
/// The message is on the server, so it is not one that was expunged.
pub(crate) fn parse_any_fetch_body(line: &[u8]) -> ImapResult<Option<(u32, Vec<u8>)>> {
    const MARKER: &[u8] = b"BODY[]";
    let Some(marker_at) = find_subsequence(line, MARKER).filter(|_| is_row(line)) else {
        return Ok(None);
    };
    let (before, value) = (&line[..marker_at], &line[marker_at + MARKER.len()..]);
    if value.starts_with(b" NIL") {
        return Ok(None);
    }
    let (payload, after) =
        literal(value).ok_or_else(|| ImapError::protocol("a message body without its literal"))?;
    let uid = uidfetch_number(before)
        .or_else(|| first_uid(before))
        .or_else(|| first_uid(after))
        .ok_or_else(|| ImapError::protocol("a message body that names no message"))?;
    Ok(Some((uid, payload.to_vec())))
}

/// Whether a response is a `FETCH` row, and not free text that names an item of one.
fn is_row(line: &[u8]) -> bool {
    let keyword = line.split(|&byte| byte == b' ' || byte == b'(').nth(1);
    keyword.is_some_and(|word| {
        word.eq_ignore_ascii_case(b"FETCH") || word.eq_ignore_ascii_case(b"UIDFETCH")
    })
}

/// The payload of the literal `value` starts with, ` {n}\r\n<n bytes>`, and what follows it.
fn literal(value: &[u8]) -> Option<(&[u8], &[u8])> {
    let value = value.strip_prefix(b" ").unwrap_or(value);
    let after_brace = value.strip_prefix(b"{")?;
    let close = after_brace.iter().position(|&b| b == b'}')?;
    let len = std::str::from_utf8(&after_brace[..close]).ok()?;
    let body = &after_brace[close + 1..];
    let body = body
        .strip_prefix(b"\r\n")
        .or_else(|| body.strip_prefix(b"\n"))?;
    body.split_at_checked(len.parse().ok()?)
}

/// The UID that numbers a `<uid> UIDFETCH (…)` line (RFC 9586), which need not repeat it as
/// a `UID` item.
fn uidfetch_number(framing: &[u8]) -> Option<u32> {
    let text = std::str::from_utf8(framing).ok()?;
    let mut words = text.split_ascii_whitespace();
    let number = words.next()?.parse().ok()?;
    let keyword = words.next()?;
    let keyword = keyword.strip_suffix('(').unwrap_or(keyword);
    keyword.eq_ignore_ascii_case("UIDFETCH").then_some(number)
}

/// The first `UID <n>` a stretch of framing names.
fn first_uid(framing: &[u8]) -> Option<u32> {
    const UID: &[u8] = b"UID ";
    let upper = framing.to_ascii_uppercase();
    let start = find_subsequence(&upper, UID)? + UID.len();
    let digits: Vec<u8> = upper[start..]
        .iter()
        .copied()
        .take_while(u8::is_ascii_digit)
        .collect();
    std::str::from_utf8(&digits).ok()?.parse().ok()
}

/// The first index at which `needle` occurs in `haystack`, if any.
fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
#[path = "parse_body_tests.rs"]
mod tests;
