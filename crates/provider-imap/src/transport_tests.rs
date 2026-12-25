//! Offline tests for the IMAP line protocol, driven over a scripted mock stream.

use engine_core::error::FailureClass;

use super::*;
use crate::mock::{MockStream, script, written};

const GREETING: &str = "* OK [CAPABILITY IMAP4rev1] Stalwart ready\r\n";

#[tokio::test]
async fn a_full_session_drives_commands_and_parses_responses() {
    let server = script(&[
        GREETING,
        "a1 OK LOGIN completed\r\n",
        "* 8 EXISTS\r\n* OK [UIDVALIDITY 1234567890] valid\r\n\
         * OK [UIDNEXT 10] next\r\na2 OK [READ-WRITE] SELECT done\r\n",
        "* 1 FETCH (UID 1 FLAGS (\\Seen) ENVELOPE \
         (\"d\" \"Hello\" ((\"A\" NIL \"a\" \"h\")) NIL NIL NIL NIL NIL NIL \"<m@h>\"))\r\n\
         a3 OK FETCH done\r\n",
    ]);
    let (stream, recorded) = MockStream::new(server);

    let mut conn = Connection::open(stream).await.unwrap();
    conn.login("alice@test.local", "pw").await.unwrap();

    let select = conn.select("INBOX").await.unwrap();
    assert_eq!(select.uid_validity, 1_234_567_890);
    assert_eq!(select.uid_next, Some(10));
    assert_eq!(select.exists, Some(8));

    let rows = conn.uid_fetch("1:8", "UID FLAGS ENVELOPE").await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].uid, 1);
    assert!(rows[0].flags.iter().any(|f| f == r"\Seen"));
    assert_eq!(
        rows[0].envelope.as_ref().unwrap().subject.as_deref(),
        Some("Hello")
    );

    // The client issued exactly the expected, correctly-tagged commands.
    let sent = written(&recorded);
    assert!(
        sent.contains("a1 LOGIN \"alice@test.local\" \"pw\""),
        "{sent}"
    );
    assert!(sent.contains("a2 SELECT \"INBOX\""), "{sent}");
    assert!(
        sent.contains("a3 UID FETCH 1:8 (UID FLAGS ENVELOPE)"),
        "{sent}"
    );
}

#[tokio::test]
async fn login_failure_maps_to_authentication() {
    let server = script(&[GREETING, "a1 NO [AUTHENTICATIONFAILED] bad credentials\r\n"]);
    let (stream, _) = MockStream::new(server);
    let mut conn = Connection::open(stream).await.unwrap();

    let err = conn.login("alice@test.local", "wrong").await.unwrap_err();
    assert_eq!(err.failure_class(), FailureClass::Authentication);
}

#[tokio::test]
async fn a_login_refused_with_limit_is_rate_limited_not_a_bad_password() {
    // Observed from a live server that had accepted the same credentials on five sessions
    // seconds earlier. Read as an authentication failure, a host tells the user their
    // password is wrong and asks for it again.
    for refusal in [
        "a1 NO [LIMIT] LOGIN Rate limit hit.\r\n",
        "a1 NO [limit] too many sessions\r\n",
    ] {
        let (stream, _) = MockStream::new(script(&[GREETING, refusal]));
        let mut conn = Connection::open(stream).await.unwrap();

        let err = conn.login("alice@test.local", "pw").await.unwrap_err();
        assert!(
            matches!(err, ImapError::RateLimited(_)),
            "{refusal}: {err:?}"
        );
        assert_eq!(err.failure_class(), FailureClass::RateLimited, "{refusal}");
    }
}

#[tokio::test]
async fn a_bye_greeting_is_a_retryable_error() {
    let (stream, _) = MockStream::new(script(&["* BYE server too busy\r\n"]));
    let err = Connection::open(stream).await.unwrap_err();
    assert_eq!(err.failure_class(), FailureClass::Retryable);
}

#[tokio::test]
async fn select_condstore_reads_highest_modseq() {
    let server = script(&[
        GREETING,
        "a1 OK LOGIN completed\r\n",
        "* 8 EXISTS\r\n* OK [UIDVALIDITY 347529756] valid\r\n\
         * OK [UIDNEXT 10] next\r\n* OK [HIGHESTMODSEQ 16] modseq\r\n\
         a2 OK [READ-WRITE] SELECT done\r\n",
    ]);
    let (stream, recorded) = MockStream::new(server);
    let mut conn = Connection::open(stream).await.unwrap();
    conn.login("alice", "pw").await.unwrap();

    let select = conn.select_condstore("INBOX").await.unwrap();
    assert_eq!(select.highest_modseq, Some(16));
    assert!(
        written(&recorded).contains("a2 SELECT \"INBOX\" (CONDSTORE)"),
        "the SELECT requests CONDSTORE"
    );
}

#[tokio::test]
async fn uid_fetch_changedsince_returns_rows_and_vanished() {
    let server = script(&[
        GREETING,
        "a1 OK LOGIN completed\r\n",
        "* VANISHED (EARLIER) 7\r\n\
         * 2 FETCH (UID 2 FLAGS (\\Flagged \\Seen) MODSEQ (24))\r\n\
         a2 OK UID FETCH completed\r\n",
    ]);
    let (stream, recorded) = MockStream::new(server);
    let mut conn = Connection::open(stream).await.unwrap();
    conn.login("alice", "pw").await.unwrap();

    let Changed {
        rows,
        vanished,
        cut,
        unplaced,
    } = conn
        .uid_fetch_changedsince("1:*", "UID FLAGS", 16)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].uid, 2);
    assert_eq!(vanished.uids, [7]);
    assert!(!cut && !unplaced);
    assert!(
        written(&recorded).contains("a2 UID FETCH 1:* (UID FLAGS) (CHANGEDSINCE 16 VANISHED)"),
        "the fetch carries CHANGEDSINCE and VANISHED"
    );
}

#[tokio::test]
async fn a_select_no_is_an_invalid_state_error() {
    let server = script(&[
        GREETING,
        "a1 OK LOGIN ok\r\n",
        "a2 NO [NONEXISTENT] mailbox does not exist\r\n",
    ]);
    let (stream, _) = MockStream::new(server);
    let mut conn = Connection::open(stream).await.unwrap();
    conn.login("a", "b").await.unwrap();

    let err = conn.select("Missing").await.unwrap_err();
    assert_eq!(err.failure_class(), FailureClass::InvalidState);
}

#[tokio::test]
async fn fetch_reassembles_a_literal_across_lines() {
    // The ENVELOPE subject arrives as a `{7}` literal the transport must inline.
    let server = script(&[
        GREETING,
        "a1 OK LOGIN ok\r\n",
        "* 1 FETCH (UID 5 ENVELOPE (NIL {7}\r\nSubject NIL NIL NIL NIL NIL NIL NIL NIL))\r\n\
         a2 OK FETCH done\r\n",
    ]);
    let (stream, _) = MockStream::new(server);
    let mut conn = Connection::open(stream).await.unwrap();
    conn.login("a", "b").await.unwrap();

    let rows = conn.uid_fetch("5", "ENVELOPE").await.unwrap();
    assert_eq!(rows[0].uid, 5);
    assert_eq!(
        rows[0].envelope.as_ref().unwrap().subject.as_deref(),
        Some("Subject")
    );
}

#[tokio::test]
async fn connection_has_a_debug_repr() {
    let (stream, _) = MockStream::new(script(&[GREETING]));
    let conn = Connection::open(stream).await.unwrap();
    assert!(format!("{conn:?}").contains("Connection"));
}

#[tokio::test]
async fn a_preauth_greeting_opens_without_login() {
    let (stream, _) = MockStream::new(script(&["* PREAUTH already authenticated\r\n"]));
    // Opening succeeds: a PREAUTH greeting is a valid (pre-authenticated) session.
    assert!(Connection::open(stream).await.is_ok());
}

#[tokio::test]
async fn append_without_a_continuation_is_a_protocol_error() {
    // The server rejects APPEND outright instead of asking for the literal.
    let server = script(&[GREETING, "a1 OK LOGIN ok\r\n", "a2 NO mailbox is full\r\n"]);
    let (stream, _) = MockStream::new(server);
    let mut conn = Connection::open(stream).await.unwrap();
    conn.login("a", "b").await.unwrap();
    assert!(conn.append("Sent", "\\Seen", None, b"x\r\n").await.is_err());
}

#[tokio::test]
async fn create_issues_the_command() {
    let server = script(&[GREETING, "a1 OK LOGIN ok\r\n", "a2 OK CREATE completed\r\n"]);
    let (stream, recorded) = MockStream::new(server);
    let mut conn = Connection::open(stream).await.unwrap();
    conn.login("a", "b").await.unwrap();
    conn.create("Sent", None).await.unwrap();
    assert!(written(&recorded).contains("a2 CREATE \"Sent\""));
}

#[tokio::test]
async fn append_sends_a_literal_and_parses_appenduid() {
    let server = script(&[
        GREETING,
        "a1 OK LOGIN ok\r\n",
        "+ OK send the literal\r\n",
        "a2 OK [APPENDUID 99 7] APPEND completed\r\n",
    ]);
    let (stream, recorded) = MockStream::new(server);
    let mut conn = Connection::open(stream).await.unwrap();
    conn.login("a", "b").await.unwrap();

    let message = b"Subject: x\r\n\r\nhi\r\n"; // 18 bytes
    let uid = conn.append("Sent", "\\Seen", None, message).await.unwrap();
    assert_eq!(uid, Some((99, 7)));

    let sent = written(&recorded);
    assert!(sent.contains("a2 APPEND \"Sent\" (\\Seen) {18}"), "{sent}");
    assert!(sent.contains("Subject: x"));
}

#[tokio::test]
async fn list_returns_every_mailbox() {
    let server = script(&[
        GREETING,
        "a1 OK LOGIN ok\r\n",
        "* LIST (\\HasNoChildren) \"/\" \"INBOX\"\r\n\
         * LIST (\\HasNoChildren \\Sent) \"/\" \"Sent\"\r\n\
         a2 OK LIST done\r\n",
    ]);
    let (stream, recorded) = MockStream::new(server);
    let mut conn = Connection::open(stream).await.unwrap();
    conn.login("a", "b").await.unwrap();

    let rows = conn.list("*").await.unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].name, "INBOX");
    assert_eq!(rows[1].name, "Sent");
    let sent = written(&recorded);
    assert!(sent.contains("a2 LIST \"\" \"*\""), "{sent}");
    // Nothing was advertised, so nothing is asked for: a return option a server never
    // claimed is a `BAD`, and the plain form is what such a server answers.
    assert!(!sent.contains("RETURN"), "{sent}");
}

#[tokio::test]
async fn list_asks_for_special_use_where_the_server_advertised_it() {
    let server = script(&[
        GREETING,
        "a1 OK LOGIN ok\r\n",
        "* LIST (\\Sent) \"/\" \"Sent\"\r\n\
         a2 OK LIST done\r\n",
    ]);
    let (stream, recorded) = MockStream::new(server);
    let mut conn = Connection::open(stream).await.unwrap();
    conn.login("a", "b").await.unwrap();
    conn.negotiated = crate::capability::Negotiated::from_capabilities(&["SPECIAL-USE".to_owned()]);

    let rows = conn.list("*").await.unwrap();

    // The Sent folder a filed copy goes to is resolved from these attributes, so a
    // server that only returns them on request must be asked (RFC 6154 §2).
    assert!(rows[0].attributes.iter().any(|a| a == r"\Sent"));
    let sent = written(&recorded);
    assert!(
        sent.contains(r#"a2 LIST "" "*" RETURN (SPECIAL-USE)"#),
        "{sent}"
    );
}

#[tokio::test]
async fn a_huge_announced_literal_is_rejected_before_allocating() {
    // A hostile server announces an enormous literal; the transport must reject it
    // (bounding the allocation) rather than try to read ~100 MB into memory.
    let server = script(&[
        GREETING,
        "a1 OK LOGIN ok\r\n",
        "* 1 FETCH (UID 1 ENVELOPE (NIL {99999999}\r\n",
    ]);
    let (stream, _) = MockStream::new(server);
    let mut conn = Connection::open(stream).await.unwrap();
    conn.login("a", "b").await.unwrap();

    let err = conn.uid_fetch("1", "ENVELOPE").await.unwrap_err();
    assert_eq!(err.failure_class(), FailureClass::Permanent);
}

#[tokio::test]
async fn uid_store_issues_a_silent_flag_command() {
    let server = script(&[GREETING, "a1 OK LOGIN ok\r\n", "a2 OK STORE completed\r\n"]);
    let (stream, recorded) = MockStream::new(server);
    let mut conn = Connection::open(stream).await.unwrap();
    conn.login("a", "b").await.unwrap();
    conn.uid_store("42", "+FLAGS.SILENT (\\Seen)")
        .await
        .unwrap();
    assert!(
        written(&recorded).contains("a2 UID STORE 42 +FLAGS.SILENT (\\Seen)"),
        "{}",
        written(&recorded)
    );
}

#[tokio::test]
async fn uid_store_no_is_an_invalid_state_error() {
    // A tagged NO (e.g. the message vanished) surfaces as InvalidState, not success.
    let server = script(&[GREETING, "a1 OK LOGIN ok\r\n", "a2 NO no such message\r\n"]);
    let (stream, _) = MockStream::new(server);
    let mut conn = Connection::open(stream).await.unwrap();
    conn.login("a", "b").await.unwrap();
    let err = conn
        .uid_store("99", "+FLAGS.SILENT (\\Deleted)")
        .await
        .unwrap_err();
    assert_eq!(err.failure_class(), FailureClass::InvalidState);
}

#[tokio::test]
async fn uid_move_quotes_the_destination() {
    let server = script(&[GREETING, "a1 OK LOGIN ok\r\n", "a2 OK MOVE completed\r\n"]);
    let (stream, recorded) = MockStream::new(server);
    let mut conn = Connection::open(stream).await.unwrap();
    conn.login("a", "b").await.unwrap();
    conn.uid_move("42", "Archive").await.unwrap();
    assert!(
        written(&recorded).contains("a2 UID MOVE 42 \"Archive\""),
        "{}",
        written(&recorded)
    );
}

#[tokio::test]
async fn uid_expunge_issues_the_command() {
    let server = script(&[
        GREETING,
        "a1 OK LOGIN ok\r\n",
        "a2 OK EXPUNGE completed\r\n",
    ]);
    let (stream, recorded) = MockStream::new(server);
    let mut conn = Connection::open(stream).await.unwrap();
    conn.login("a", "b").await.unwrap();
    conn.uid_expunge("42").await.unwrap();
    assert!(
        written(&recorded).contains("a2 UID EXPUNGE 42"),
        "{}",
        written(&recorded)
    );
}

#[tokio::test]
async fn append_tolerates_an_untagged_response_before_the_continuation() {
    // A server may interleave an unsolicited untagged response (here `* 5 EXISTS`)
    // before the `+` continuation; APPEND must skip it, not fail.
    let server = script(&[
        GREETING,
        "a1 OK LOGIN ok\r\n",
        "* 5 EXISTS\r\n+ OK send the literal\r\n",
        "a2 OK [APPENDUID 99 7] APPEND completed\r\n",
    ]);
    let (stream, _) = MockStream::new(server);
    let mut conn = Connection::open(stream).await.unwrap();
    conn.login("a", "b").await.unwrap();

    let uid = conn
        .append("Sent", "\\Seen", None, b"Subject: x\r\n\r\nhi\r\n")
        .await
        .unwrap();
    assert_eq!(uid, Some((99, 7)));
}

#[tokio::test]
async fn a_literal_announced_with_a_bare_lf_is_still_read_as_one() {
    // IMAP has always taken `{n}` and a bare LF as a literal; ManageSieve's stricter reading must
    // not change that.
    let (stream, _) = crate::mock::MockStream::new(b"* 1 FETCH (BODY[] {3}\nabc)\r\n".to_vec());
    let mut connection = Connection::resume(stream);
    let line = connection.read_line().await.unwrap();
    assert_eq!(line, b"* 1 FETCH (BODY[] {3}\nabc)\r\n");
}

/// A quoted string cannot carry CR, LF or NUL (RFC 3501 §9 `quoted`, RFC 9051 §9): a password
/// holding CRLF would end the `LOGIN` line early and send what follows as a command of its own.
/// Such a credential is refused as one that cannot be presented, and nothing is written.
#[tokio::test]
async fn a_login_credential_a_quoted_string_cannot_carry_sends_nothing() {
    for (user, password) in [
        ("alice@test.local", "pw\r\na2 DELETE INBOX"),
        ("alice@test.local", "pw\nx"),
        ("alice@test.local\r\n", "pw"),
        ("alice\0@test.local", "pw"),
    ] {
        let server = script(&[GREETING, "a1 OK LOGIN completed\r\n"]);
        let (stream, recorded) = MockStream::new(server);
        let mut conn = Connection::open(stream).await.unwrap();

        let err = conn.login(user, password).await.unwrap_err();

        assert!(matches!(err, ImapError::Credential(_)), "{err:?}");
        assert_eq!(err.failure_class(), FailureClass::Permanent);
        assert!(!err.to_string().contains("pw"), "{err}");
        assert_eq!(
            engine_provider::ProviderError::from(err).credential_failure(),
            Some(engine_provider::CredentialFailureKind::Form)
        );
        assert_eq!(written(&recorded), "", "nothing reaches the server");
    }
}
