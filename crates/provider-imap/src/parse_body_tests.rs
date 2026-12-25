//! Tests for [`crate::parse_body`].

use super::{parse_any_fetch_body, parse_fetch_body};
use crate::error::{ImapError, ImapResult};

#[track_caller]
fn unreadable<T: std::fmt::Debug>(parsed: &ImapResult<T>) {
    assert!(matches!(parsed, Err(ImapError::Protocol(_))), "{parsed:?}");
}

/// Builds the `Vec<Vec<u8>>` shape the transport hands the parsers (each entry is
/// one untagged response body, `* ` already stripped).
fn lines(strs: &[&str]) -> Vec<Vec<u8>> {
    strs.iter().map(|s| s.as_bytes().to_vec()).collect()
}

#[test]
fn fetch_body_extracts_the_literal_payload_for_its_uid() {
    // The transport inlines the `{n}` literal: the untagged entry is the framing,
    // the n raw bytes, then the closing `)`.
    let body = "Subject: x\r\n\r\nbody bytes";
    let line = format!("3 FETCH (UID 7 BODY[] {{{}}}\r\n{body})", body.len());
    let raw = parse_fetch_body(&lines(&[&line]), 7).unwrap().unwrap();
    assert_eq!(raw, body.as_bytes());
}

#[test]
fn fetch_body_accepts_a_uid_that_follows_the_literal() {
    // `UID FETCH n (BODY.PEEK[])` obliges the server to return a UID nobody asked for, and
    // RFC 9051 orders no FETCH item, so a server that appends rather than prepends puts it
    // after the payload. Observed from Proton Mail Bridge, whose reply frames as
    // `* 1449 FETCH (BODY[] {n}\r\n<payload> UID 1449)`; reading only the prefix finds no UID
    // on any message and reports every body as expunged.
    let body = "Subject: x\r\n\r\nbody bytes";
    let line = format!("1449 FETCH (BODY[] {{{}}}\r\n{body} UID 1449)", body.len());
    let raw = parse_fetch_body(&lines(&[&line]), 1449).unwrap().unwrap();
    assert_eq!(raw, body.as_bytes());
}

#[test]
fn a_body_is_not_named_by_a_uid_inside_the_payload() {
    // Framing on either side of the literal names the UID; the payload between them never
    // does, so a message whose own bytes mention one cannot pass itself off as its framing.
    let body = "Subject: x\r\n\r\nUID 7 appears in this body";
    let line = format!("3 FETCH (BODY[] {{{}}}\r\n{body})", body.len());
    unreadable(&parse_fetch_body(&lines(&[&line]), 7));
    unreadable(&parse_any_fetch_body(line.as_bytes()));
}

#[test]
fn fetch_body_ignores_a_line_for_another_uid() {
    // A piggybacked FETCH for a different UID (and the `UID 70` red herring) must not
    // be mistaken for our UID 7's body.
    let body = "wrong message";
    let line = format!("3 FETCH (UID 70 BODY[] {{{}}}\r\n{body})", body.len());
    assert_eq!(parse_fetch_body(&lines(&[&line]), 7).unwrap(), None);
}

/// No row, one without the item and one without a value for it: the server gave no body. The free
/// text of a status response may name the item.
#[test]
fn a_body_the_server_did_not_give_is_none() {
    assert_eq!(parse_fetch_body(&[], 7).unwrap(), None);
    for line in [
        "3 FETCH (UID 7 FLAGS (\\Seen))",
        "3 FETCH (UID 7 BODY[] NIL)",
        "NO BODY[] of 3 is damaged",
    ] {
        assert_eq!(parse_fetch_body(&lines(&[line]), 7).unwrap(), None);
        assert_eq!(parse_any_fetch_body(line.as_bytes()).unwrap(), None);
    }
}

/// The server sent a body and it cannot be read. That is no message gone from the server.
#[test]
fn a_body_that_cannot_be_read_is_an_error() {
    for line in [
        "3 FETCH (UID 7 BODY[] {999}\r\nonly a few bytes)",
        "3 FETCH (UID 7 BODY[] {x}\r\nbytes)",
        "3 FETCH (UID 7 BODY[] {5})",
        "3 FETCH (UID 7 BODY[])",
    ] {
        unreadable(&parse_fetch_body(&lines(&[line]), 7));
        unreadable(&parse_any_fetch_body(line.as_bytes()));
    }
}
