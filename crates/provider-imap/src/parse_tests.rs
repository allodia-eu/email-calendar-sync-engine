//! Offline tests for the IMAP response parsers, including adversarial input.

use super::*;

/// Builds the `Vec<Vec<u8>>` shape the transport hands the parsers (each entry is
/// one untagged response body, `* ` already stripped).
fn lines(strs: &[&str]) -> Vec<Vec<u8>> {
    strs.iter().map(|s| s.as_bytes().to_vec()).collect()
}

#[test]
fn select_extracts_uidvalidity_uidnext_and_exists() {
    let data = parse_select(&lines(&[
        "8 EXISTS",
        "0 RECENT",
        "OK [UIDVALIDITY 1234567890] UIDs valid",
        "OK [UIDNEXT 10] Predicted next UID",
        r"FLAGS (\Answered \Flagged \Deleted \Seen \Draft)",
    ]))
    .unwrap();
    assert_eq!(data.uid_validity, 1_234_567_890);
    assert_eq!(data.uid_next, Some(10));
    assert_eq!(data.exists, Some(8));
}

#[test]
fn select_without_uidvalidity_is_a_protocol_error() {
    // Identity cannot be keyed without UIDVALIDITY, so this must fail, not default.
    let err = parse_select(&lines(&["3 EXISTS", "OK [UIDNEXT 4] no validity here"])).unwrap_err();
    assert_eq!(
        err.failure_class(),
        engine_core::error::FailureClass::Permanent
    );
}

#[test]
fn select_reads_highest_modseq_when_condstore_is_enabled() {
    // A `SELECT … (CONDSTORE)` adds `[HIGHESTMODSEQ n]`; a plain SELECT does not.
    let with_modseq = parse_select(&lines(&[
        "8 EXISTS",
        "OK [UIDVALIDITY 347529756] UIDs valid",
        "OK [UIDNEXT 10] Next predicted UID",
        "OK [HIGHESTMODSEQ 16] Highest Modseq",
    ]))
    .unwrap();
    assert_eq!(with_modseq.highest_modseq, Some(16));

    let plain = parse_select(&lines(&[
        "8 EXISTS",
        "OK [UIDVALIDITY 347529756] UIDs valid",
        "OK [UIDNEXT 10] Next predicted UID",
    ]))
    .unwrap();
    assert_eq!(plain.highest_modseq, None);
}

#[test]
fn list_parses_attributes_delimiter_and_name() {
    let rows = parse_list(&lines(&[
        r#"LIST (\HasNoChildren) "/" "INBOX""#,
        r#"LIST (\HasNoChildren \Sent) "/" "Sent""#,
        r#"LIST (\HasNoChildren) "/" "Archive""#,
    ]))
    .unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].name, "INBOX");
    assert_eq!(rows[0].delimiter.as_deref(), Some("/"));
    assert_eq!(rows[1].name, "Sent");
    assert!(rows[1].attributes.iter().any(|a| a == r"\Sent"));
    assert_eq!(rows[2].name, "Archive");
    assert!(rows[2].attributes.iter().all(|a| a != r"\Sent"));
}

#[test]
fn list_unescapes_a_quoted_name() {
    let rows = parse_list(&lines(&[r#"LIST () "/" "weird\"name""#])).unwrap();
    assert_eq!(rows[0].name, r#"weird"name"#);
    // A NIL delimiter (flat namespace) is preserved as None.
    let flat = parse_list(&lines(&[r#"LIST () NIL "Flat""#])).unwrap();
    assert_eq!(flat[0].delimiter, None);
}

#[test]
fn a_nonstandard_escape_keeps_its_bytes_rather_than_failing_the_response() {
    // `QUOTED-CHAR` allows `\` only before `"` or `\` (RFC 9051), so an escaped delimiter is
    // a server getting it wrong. It is also the only way IMAP lets one name a folder whose
    // own name contains the delimiter, which is why Proton Mail Bridge sends it. Refusing the
    // line would lose every mailbox on it, so the bytes survive for `mail::split_at` to read.
    let rows = parse_list(&lines(&[
        r#"LIST () "/" "Labels/example.com 29\/01\/2021""#,
    ]))
    .unwrap();
    assert_eq!(rows[0].name, r"Labels/example.com 29\/01\/2021");
    // A legal escape still resolves, and an unterminated string is still an error.
    let legal = parse_list(&lines(&[r#"LIST () "/" "weird\\name""#])).unwrap();
    assert_eq!(legal[0].name, r"weird\name");
}

#[test]
fn a_completion_line_is_not_a_list_row() {
    // A tagged completion's detail begins with the command name and, on Dovecot, ends in
    // a period: `List completed (0.003 + 0.000 + 0.002 secs).` — four items, whose first
    // matches the keyword and whose last is a bare `.` sitting where the mailbox name
    // goes. Only untagged lines carry `LIST` data, but the parser must not be the only
    // thing standing between the two.
    let rows = parse_list(&lines(&[
        r#"LIST (\HasNoChildren) "/" "INBOX""#,
        "List completed (0.003 + 0.000 + 0.002 secs).",
    ]))
    .unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].name, "INBOX");
}

#[test]
fn a_quoted_string_carrying_raw_utf8_decodes_as_utf8_not_latin1() {
    // A server may send a display name / mailbox name as a raw-UTF-8 quoted string
    // (RFC 6855 UTF8=ACCEPT), not an RFC 2047 encoded-word. The bytes for "Café"
    // are C-a-f-0xC3-0xA9; a per-byte cast would yield the mojibake "CafÃ©".
    let mut line = br#"1 FETCH (UID 1 ENVELOPE (NIL "Caf"#.to_vec();
    line.extend_from_slice(&[0xC3, 0xA9]); // é in UTF-8
    line.extend_from_slice(br#"" NIL NIL NIL NIL NIL NIL NIL NIL))"#);
    let rows = parse_fetch(&[line]).unwrap();
    assert_eq!(
        rows[0].envelope.as_ref().unwrap().subject.as_deref(),
        Some("Café")
    );
}

#[test]
fn fetch_parses_uid_flags_internaldate_size_and_envelope() {
    let line = concat!(
        r#"1 FETCH (UID 1 FLAGS (\Seen \Flagged harness) "#,
        r#"INTERNALDATE "18-Mar-2026 10:00:00 +0000" RFC822.SIZE 2048 "#,
        r#"ENVELOPE ("Wed, 18 Mar 2026 10:00:00 +0000" "Harness baseline message" "#,
        r#"(("Alice Tester" NIL "alice" "test.local")) "#,
        r#"(("Alice Tester" NIL "alice" "test.local")) NIL "#,
        r#"(("Bob Tester" NIL "bob" "test.local")) NIL NIL NIL "#,
        r#""<baseline-0001@test.local>"))"#,
    );
    let rows = parse_fetch(&lines(&[line])).unwrap();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.uid, 1);
    assert_eq!(row.flags, vec![r"\Seen", r"\Flagged", "harness"]);
    assert_eq!(
        row.internal_date.as_deref(),
        Some("18-Mar-2026 10:00:00 +0000")
    );
    assert_eq!(row.size, Some(2048));

    let env = row.envelope.as_ref().unwrap();
    assert_eq!(env.subject.as_deref(), Some("Harness baseline message"));
    assert_eq!(env.from[0].name.as_deref(), Some("Alice Tester"));
    assert_eq!(env.from[0].mailbox.as_deref(), Some("alice"));
    assert_eq!(env.from[0].host.as_deref(), Some("test.local"));
    assert_eq!(env.to[0].mailbox.as_deref(), Some("bob"));
    assert_eq!(env.cc, []);
    assert_eq!(
        env.message_id.as_deref(),
        Some("<baseline-0001@test.local>")
    );
}

#[test]
fn fetch_bodystructure_marks_regular_attachments() {
    let line = concat!(
        r#"1 FETCH (UID 1 BODYSTRUCTURE (("#,
        r#""TEXT" "PLAIN" ("CHARSET" "UTF-8") NIL NIL "7BIT" 2 1)"#,
        r#"("#,
        r#""APPLICATION" "PDF" ("NAME" "report.pdf") NIL NIL "BASE64" 3 NIL "#,
        r#"("ATTACHMENT" ("FILENAME" "report.pdf")) NIL)"#,
        r#" "MIXED" ("BOUNDARY" "b")))"#,
    );
    let rows = parse_fetch(&lines(&[line])).unwrap();
    assert_eq!(rows[0].has_attachment, Some(true));
}

#[test]
fn fetch_bodystructure_keeps_cid_inline_images_out_of_the_attachment_flag() {
    let line = concat!(
        r#"1 FETCH (UID 1 BODYSTRUCTURE ("IMAGE" "PNG" ("NAME" "logo.png") "#,
        r#""<logo@cid>" NIL "BASE64" 12 NIL ("INLINE" ("FILENAME" "logo.png")) NIL))"#,
    );
    let rows = parse_fetch(&lines(&[line])).unwrap();
    assert_eq!(rows[0].has_attachment, Some(false));
}

#[test]
fn fetch_bodystructure_keeps_undisposed_cid_images_out_of_the_attachment_flag() {
    let line = concat!(
        r#"1 FETCH (UID 1 BODYSTRUCTURE ("IMAGE" "PNG" ("NAME" "logo.png") "#,
        r#""<logo@cid>" NIL "BASE64" 12 NIL NIL NIL))"#,
    );
    let rows = parse_fetch(&lines(&[line])).unwrap();
    assert_eq!(rows[0].has_attachment, Some(false));
}

#[test]
fn fetch_bodystructure_marks_inline_named_files_without_content_id() {
    let line = concat!(
        r#"1 FETCH (UID 1 BODYSTRUCTURE ("APPLICATION" "PDF" ("NAME" "preview.pdf") "#,
        r#"NIL NIL "BASE64" 12 NIL ("INLINE" ("FILENAME" "preview.pdf")) NIL))"#,
    );
    let rows = parse_fetch(&lines(&[line])).unwrap();
    assert_eq!(rows[0].has_attachment, Some(true));
}

#[test]
fn fetch_bodystructure_ignores_a_name_param_on_a_text_body_part() {
    // A `text/html` body part carrying a stray `name` parameter (no disposition) is the message
    // body, not a download — it must not raise a spurious paperclip.
    let line = concat!(
        r#"1 FETCH (UID 1 BODYSTRUCTURE (("#,
        r#""TEXT" "PLAIN" ("CHARSET" "UTF-8") NIL NIL "7BIT" 10 1)"#,
        r#"("#,
        r#""TEXT" "HTML" ("CHARSET" "UTF-8" "NAME" "body.html") NIL NIL "7BIT" 20 1)"#,
        r#" "ALTERNATIVE" ("BOUNDARY" "a")))"#,
    );
    let rows = parse_fetch(&lines(&[line])).unwrap();
    assert_eq!(rows[0].has_attachment, Some(false));
}

#[test]
fn fetch_bodystructure_marks_inline_files_named_via_rfc2231() {
    // A non-ASCII filename delivered as RFC 2231 continuations (`FILENAME*0*`/`*1*`) on an
    // inline part still names a downloadable file.
    let line = concat!(
        r#"1 FETCH (UID 1 BODYSTRUCTURE ("APPLICATION" "OCTET-STREAM" NIL NIL NIL "BASE64" 100 "#,
        r#"NIL ("INLINE" ("FILENAME*0*" "utf-8''%E2%82%AC" "FILENAME*1*" "rate.bin")) NIL))"#,
    );
    let rows = parse_fetch(&lines(&[line])).unwrap();
    assert_eq!(rows[0].has_attachment, Some(true));
}

#[test]
fn fetch_bodystructure_reads_message_global_disposition_like_rfc822() {
    // `message/global` (RFC 6532) uses the same extended envelope+body+lines layout as
    // `message/rfc822`, so its `attachment` disposition must be read at the right index.
    let line = concat!(
        r#"1 FETCH (UID 1 BODYSTRUCTURE ("MESSAGE" "GLOBAL" NIL NIL NIL "7BIT" 500 "#,
        r#"(NIL "sub" NIL NIL NIL NIL NIL NIL NIL "<m@h>") "#,
        r#"("TEXT" "PLAIN" ("CHARSET" "UTF-8") NIL NIL "7BIT" 100 5) 20 NIL "#,
        r#"("ATTACHMENT" ("FILENAME" "forward.eml")) NIL))"#,
    );
    let rows = parse_fetch(&lines(&[line])).unwrap();
    assert_eq!(rows[0].has_attachment, Some(true));
}

#[test]
fn fetch_reads_a_references_header_as_a_quoted_string() {
    // `BODY[HEADER.FIELDS (REFERENCES)]` does not tokenize as a single atom key:
    // the section spec splits into `BODY[HEADER.FIELDS` + `(REFERENCES)` + `]`
    // before the value. The parser must consume the whole spec and keep the value.
    let line = concat!(
        r#"1 FETCH (UID 1 ENVELOPE (NIL "s" NIL NIL NIL NIL NIL NIL NIL "<m@h>") "#,
        r#"BODY[HEADER.FIELDS (REFERENCES)] "References: <a@x> <b@y>")"#,
    );
    let rows = parse_fetch(&lines(&[line])).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].uid, 1);
    assert_eq!(
        rows[0].header_fields.as_deref(),
        Some("References: <a@x> <b@y>")
    );
    // The envelope alongside it is still parsed (the spec drain stops at `]`).
    assert_eq!(
        rows[0].envelope.as_ref().unwrap().message_id.as_deref(),
        Some("<m@h>")
    );
}

#[test]
fn fetch_reads_a_references_header_as_a_literal() {
    // The same item delivered as a `{n}` literal the transport inlined.
    let mut line = b"2 FETCH (UID 7 BODY[HEADER.FIELDS (REFERENCES)] {27}\r\n".to_vec();
    line.extend_from_slice(b"References: <a@x> <b@y>\r\n\r\n");
    line.push(b')');
    let rows = parse_fetch(&[line]).unwrap();
    assert_eq!(rows[0].uid, 7);
    assert_eq!(
        rows[0].header_fields.as_deref(),
        Some("References: <a@x> <b@y>\r\n\r\n")
    );
}

#[test]
fn fetch_handles_a_missing_or_empty_references_header() {
    // An empty echoed value (no References header) leaves the row's references
    // empty; a row that omits the item entirely leaves it None.
    let with_empty = concat!(
        r#"1 FETCH (UID 1 ENVELOPE (NIL NIL NIL NIL NIL NIL NIL NIL NIL NIL) "#,
        r#"BODY[HEADER.FIELDS (REFERENCES)] "")"#,
    );
    let rows = parse_fetch(&lines(&[with_empty])).unwrap();
    assert_eq!(rows[0].header_fields.as_deref(), Some(""));

    let without = "2 FETCH (UID 2 RFC822.SIZE 10)";
    let rows = parse_fetch(&lines(&[without])).unwrap();
    assert_eq!(rows[0].header_fields, None);
}

#[test]
fn fetch_skips_unsolicited_flag_only_rows() {
    // A flag update with no UID is not a usable mail object; skip it, don't error.
    let rows = parse_fetch(&lines(&[r"2 FETCH (FLAGS (\Seen))"])).unwrap();
    assert_eq!(rows, []);
}

#[test]
fn fetch_reads_a_literal_string() {
    // ENVELOPE subject delivered as a `{7}` literal the transport inlined.
    let line =
        b"3 FETCH (UID 9 ENVELOPE (NIL {7}\r\nSubject NIL NIL NIL NIL NIL NIL NIL NIL))".to_vec();
    let rows = parse_fetch(&[line]).unwrap();
    assert_eq!(rows[0].uid, 9);
    assert_eq!(
        rows[0].envelope.as_ref().unwrap().subject.as_deref(),
        Some("Subject")
    );
}

#[test]
fn parsers_reject_malformed_input_without_panicking() {
    // Each adversarial body must return an error (or empty), never panic.
    // A stray `)` and deep nesting are the cases that must terminate (no infinite
    // loop, no stack overflow), not just "not panic".
    let deep_nest = b"1 FETCH "
        .iter()
        .copied()
        .chain(std::iter::repeat_n(b'(', 5000))
        .collect();
    let hostile: Vec<Vec<u8>> = vec![
        b"((((".to_vec(),
        b"))))".to_vec(),
        b") stray closer".to_vec(),
        b"\"unterminated".to_vec(),
        b"{999}\r\nshort".to_vec(),
        b"{notanumber}".to_vec(),
        b"\"bad\\zescape\"".to_vec(),
        b"\xff\xfe\x00 )(  garbage".to_vec(),
        b"1 FETCH (UID)".to_vec(),
        b"1 FETCH".to_vec(),
        b"".to_vec(),
        deep_nest,
    ];
    for case in &hostile {
        let batch = vec![case.clone()];
        // None of these should panic, hang, or overflow; Err or empty is fine.
        let _ = parse_fetch(&batch);
        let _ = parse_list(&batch);
        let _ = parse_select(&batch);
    }
    // A structurally broken list is a hard protocol error for FETCH.
    assert!(parse_fetch(&[b"1 FETCH ((((".to_vec()]).is_err());
    // Depth-bounded: deep nesting errors rather than overflowing the stack.
    let too_deep: Vec<u8> = std::iter::repeat_n(b'(', 5000).collect();
    assert!(parse_list(&[too_deep]).is_err());
}

#[test]
fn envelope_handles_all_nil_addresses() {
    // Every address slot NIL — no addresses, no message-id, no panic.
    let line = "4 FETCH (UID 12 ENVELOPE (NIL NIL NIL NIL NIL NIL NIL NIL NIL NIL))";
    let rows = parse_fetch(&lines(&[line])).unwrap();
    let env = rows[0].envelope.as_ref().unwrap();
    assert!(env.from.is_empty() && env.to.is_empty());
    assert_eq!(env.subject, None);
    assert_eq!(env.message_id, None);
}

/// A row that is there and cannot be read says so, and of which message: left out, it would read as
/// a message the server did not give.
#[test]
fn a_row_that_cannot_be_read_is_an_error_that_names_its_message() {
    let whole = r#"INTERNALDATE "18-Mar-2026 10:00:00 +0000" RFC822.SIZE 10"#;
    for (row, named) in [
        ("3 FETCH (UID 7 FLAGS ()", "number 3"),
        ("3 FETCH", "number 3"),
        ("3 FETCH NIL", "number 3"),
        ("3 FETCH (UID 7x FLAGS ())", "number 3"),
        ("3 FETCH (UID 0 FLAGS ())", "number 3"),
        ("3 FETCH (UID 4294967296 FLAGS ())", "number 3"),
        ("4294967296 UIDFETCH (FLAGS ())", "UID 4294967296"),
        ("7 UIDFETCH (FLAGS 1)", "UID 7"),
        ("3 FETCH (FLAGS \\Seen UID 7)", "UID 7"),
        ("3 FETCH (UID 7 FLAGS (\"\\\\Seen\"))", "UID 7"),
        ("3 FETCH (UID 7 FLAGS)", "UID 7"),
        ("3 FETCH (UID 7 (FLAGS ()))", "UID 7"),
        ("3 FETCH (UID 7 ENVELOPE \"x\")", "UID 7"),
        (
            "3 FETCH (UID 7 BODY[HEADER.FIELDS (REFERENCES)] (x))",
            "UID 7",
        ),
        ("3 FETCH (UID 7 BODY[HEADER.FIELDS (REFERENCES)])", "UID 7"),
        ("3 FETCH (UID 7 INTERNALDATE (x))", "UID 7"),
        ("3 FETCH (UID 7 RFC822.SIZE x)", "UID 7"),
        (&format!("3 FETCH (UID 7 {whole} ENVELOPE x)"), "UID 7"),
        (&format!("3 FETCH (UID 7 {whole} FLAGS x)"), "UID 7"),
    ] {
        let err = parse_fetch(&lines(&["1 FETCH (UID 1 FLAGS ())", row])).unwrap_err();
        assert!(matches!(err, ImapError::Protocol(_)), "{row}: {err}");
        assert!(
            err.to_string().contains(&format!("message {named} ")),
            "{row}: {err}"
        );
    }
}

/// What the server leaves out, or gives no value of, is not a fault of the reader's.
#[test]
fn a_row_the_server_gave_in_part_is_read_for_what_it_has() {
    let date = r#"INTERNALDATE "18-Mar-2026 10:00:00 +0000""#;
    for row in [
        &format!("3 FETCH (UID 7 {date} RFC822.SIZE x)"),
        &format!("3 FETCH (UID 7 {date} RFC822.SIZE -1 ENVELOPE NIL FLAGS NIL)"),
        "3 FETCH (UID 7 INTERNALDATE (x) ENVELOPE (NIL NIL))",
        r#"3 FETCH (UID 7 INTERNALDATE "00-Xxx-0000" X-NEW (1 2) MODSEQ x)"#,
    ] {
        let rows = parse_fetch(&lines(&[row])).unwrap();
        assert!(rows[0].uid == 7 && rows[0].is_message(), "{row}: {rows:?}");
    }
    let bare = parse_fetch(&lines(&["3 FETCH (UID 7 INTERNALDATE NIL ENVELOPE NIL)"])).unwrap();
    assert!(!bare[0].is_message());
}

/// The text of a status response is free, and a keyword or a capability may be called `FETCH`.
#[test]
fn a_response_that_is_no_row_is_skipped_whatever_it_holds() {
    let others = lines(&[
        "OK FETCH (slow, today",
        "OK [ALERT] 8) \"moving\" \"mail",
        "NO 3 unreadable)",
        "FLAGS (FETCH",
        "4 EXISTS",
        "",
    ]);
    assert_eq!(parse_fetch(&others).unwrap(), []);
}

/// A sender chooses how deep a message nests, and servers describe a hundred levels (Dovecot's
/// own bound). One such message must not stop its folder.
#[test]
fn a_structure_a_hundred_parts_deep_is_read() {
    let part = r#"("APPLICATION" "PDF" NIL NIL NIL "BASE64" 3)"#;
    let row = format!(
        "1 FETCH (UID 1 BODYSTRUCTURE {}{part}{})",
        "(".repeat(100),
        " \"MIXED\")".repeat(100)
    );
    assert_eq!(
        parse_fetch(&lines(&[&row])).unwrap()[0].has_attachment,
        Some(true)
    );
}
