//! Offline tests for the provider's `submit_over` SMTP dispatch and Sent-copy
//! filing, driven over mock streams.
//!
//! Sibling of `provider_tests.rs` (kept separate so that file stays at its line
//! limit).

use engine_core::{
    ids::{MailboxId, MessageIdHeader},
    mail::EmailAddress,
};
use engine_provider::Draft;

use super::ImapProvider;
use crate::{
    mock::{MockStream, script, written},
    transport::Connection,
};

fn submit_draft() -> Draft {
    Draft::new(
        MessageIdHeader::new("offline-send@host").unwrap(),
        EmailAddress::new("alice@test.local"),
        vec![EmailAddress::new("bob@test.local")],
        "Hi",
        "body",
    )
}

const GREETING: &str = "* OK ready\r\n";
const LOGIN_OK: &str = "a1 OK LOGIN ok\r\n";

/// Builds a provider bound to INBOX over a mock that has greeted and accepted login.
async fn connected_provider(server: Vec<u8>) -> ImapProvider<MockStream> {
    let (stream, _) = MockStream::new(server);
    let mut conn = Connection::open(stream).await.unwrap();
    conn.login("alice", "pw").await.unwrap();
    ImapProvider::with_connection(conn, MailboxId::try_from("INBOX").unwrap())
}

#[tokio::test]
async fn submit_over_smtp_delivers_and_files_the_sent_copy() {
    // The IMAP side files the Sent copy: LIST resolves the real `\Sent` folder
    // (no CREATE needed), then APPEND (with APPENDUID).
    let imap = script(&[
        GREETING,
        LOGIN_OK,
        "* LIST (\\HasNoChildren \\Sent) \"/\" \"Sent\"\r\na2 OK LIST done\r\n",
        "+ OK send literal\r\n",
        "a3 OK [APPENDUID 50 9] APPEND completed\r\n",
    ]);
    let provider = connected_provider(imap).await;

    // The SMTP side delivers cleanly.
    let smtp = script(&[
        "220 mail\r\n",
        "250 OK\r\n",
        "250 2.1.0 OK\r\n",
        "250 2.1.5 OK\r\n",
        "354 go ahead\r\n",
        "250 2.0.0 queued\r\n",
        "221 bye\r\n",
    ]);
    let (smtp_stream, smtp_recorded) = MockStream::new(smtp);

    let receipt = provider
        .submit_over(
            smtp_stream,
            &submit_draft(),
            None,
            &engine_provider::HandOver::new(&engine_provider::Unrecorded),
        )
        .await
        .unwrap();

    // The receipt carries the real Sent key from APPENDUID, and the sent Message-ID.
    assert_eq!(receipt.email_key.as_str(), "imap:v50:u9@Sent");
    assert_eq!(receipt.message_id.as_str(), "offline-send@host");
    assert!(written(&smtp_recorded).contains("MAIL FROM:<alice@test.local>"));
}

#[tokio::test]
async fn submit_over_hides_bcc_on_the_wire_but_keeps_it_in_the_sent_copy() {
    // Build the provider over a RECORDED IMAP stream so we can inspect the Sent-copy APPEND.
    // The script: greeting + login (consumed by `login`), then LIST resolves `\Sent` and the
    // APPEND literal is accepted.
    let (imap_stream, imap_recorded) = MockStream::new(script(&[
        GREETING,
        LOGIN_OK,
        "* LIST (\\HasNoChildren \\Sent) \"/\" \"Sent\"\r\na2 OK LIST done\r\n",
        "+ OK send literal\r\n",
        "a3 OK [APPENDUID 50 9] APPEND completed\r\n",
    ]));
    let mut conn = Connection::open(imap_stream).await.unwrap();
    conn.login("alice", "pw").await.unwrap();
    let provider = ImapProvider::with_connection(conn, MailboxId::try_from("INBOX").unwrap());

    // One reply per command: greeting, EHLO, MAIL, then a RCPT for EACH of To+Cc+Bcc
    // (three), DATA, queued, bye.
    let smtp = script(&[
        "220 mail\r\n",
        "250 OK\r\n",
        "250 2.1.0 OK\r\n",
        "250 2.1.5 OK\r\n",
        "250 2.1.5 OK\r\n",
        "250 2.1.5 OK\r\n",
        "354 go ahead\r\n",
        "250 2.0.0 queued\r\n",
        "221 bye\r\n",
    ]);
    let (smtp_stream, smtp_recorded) = MockStream::new(smtp);

    let draft = submit_draft()
        .with_cc(vec![EmailAddress::new("carol@test.local")])
        .with_bcc(vec![EmailAddress::new("dave@test.local")]);
    provider
        .submit_over(
            smtp_stream,
            &draft,
            None,
            &engine_provider::HandOver::new(&engine_provider::Unrecorded),
        )
        .await
        .unwrap();

    // --- The over-the-wire message (what recipients receive) ---
    let conversation = written(&smtp_recorded);
    // Every recipient — To, Cc, AND Bcc — gets an envelope `RCPT TO`.
    assert!(
        conversation.contains("RCPT TO:<bob@test.local>\r\n"),
        "{conversation}"
    );
    assert!(
        conversation.contains("RCPT TO:<carol@test.local>\r\n"),
        "{conversation}"
    );
    assert!(
        conversation.contains("RCPT TO:<dave@test.local>\r\n"),
        "{conversation}"
    );
    // The transmitted message carries a visible `Cc:` header but NEVER a `Bcc:` one.
    assert!(
        conversation.contains("Cc: carol@test.local\r\n"),
        "{conversation}"
    );
    assert!(!conversation.contains("Bcc:"), "{conversation}");
    // The Cc address appears twice (the envelope `RCPT TO` AND the `Cc:` header), but the Bcc
    // address appears exactly ONCE — only in the envelope, never in the transmitted message —
    // so no recipient can see it.
    assert_eq!(
        conversation.matches("carol@test.local").count(),
        2,
        "{conversation}"
    );
    assert_eq!(
        conversation.matches("dave@test.local").count(),
        1,
        "{conversation}"
    );

    // --- The filed Sent copy (what the SENDER keeps) ---
    // The APPENDed Sent copy DOES carry the `Bcc:` header, so the sender's Sent folder records
    // whom they Bcc'd — the other half of the Outlook/Thunderbird behavior.
    let appended = written(&imap_recorded);
    assert!(appended.contains("Bcc: dave@test.local\r\n"), "{appended}");
    assert!(appended.contains("Cc: carol@test.local\r\n"), "{appended}");
}

#[tokio::test]
async fn submit_over_deduplicates_a_recipient_listed_in_both_to_and_cc() {
    let provider = connected_provider(script(&[
        GREETING,
        LOGIN_OK,
        "* LIST (\\HasNoChildren \\Sent) \"/\" \"Sent\"\r\na2 OK LIST done\r\n",
        "+ OK send literal\r\n",
        "a3 OK [APPENDUID 50 9] APPEND completed\r\n",
    ]))
    .await;
    // Exactly ONE RCPT reply: bob is in both To and Cc but the envelope de-duplicates him.
    let smtp = script(&[
        "220 mail\r\n",
        "250 OK\r\n",
        "250 2.1.0 OK\r\n",
        "250 2.1.5 OK\r\n",
        "354 go ahead\r\n",
        "250 2.0.0 queued\r\n",
        "221 bye\r\n",
    ]);
    let (smtp_stream, smtp_recorded) = MockStream::new(smtp);

    // submit_draft()'s To is bob@test.local; adding him to Cc must not yield a second RCPT.
    let draft = submit_draft().with_cc(vec![EmailAddress::new("bob@test.local")]);
    provider
        .submit_over(
            smtp_stream,
            &draft,
            None,
            &engine_provider::HandOver::new(&engine_provider::Unrecorded),
        )
        .await
        .unwrap();

    let conversation = written(&smtp_recorded);
    assert_eq!(
        conversation.matches("RCPT TO:").count(),
        1,
        "{conversation}"
    );
}

#[tokio::test]
async fn submit_over_smtp_maps_a_lost_ack_to_needs_confirmation() {
    // SMTP fails (lost post-DATA ack) before the Sent APPEND, so the IMAP side is
    // only greeted and logged in.
    let provider = connected_provider(script(&[GREETING, LOGIN_OK])).await;
    let smtp = script(&[
        "220 mail\r\n",
        "250 OK\r\n",
        "250 2.1.0 OK\r\n",
        "250 2.1.5 OK\r\n",
        "354 go ahead\r\n",
        // EOF: no post-DATA reply.
    ]);
    let (smtp_stream, _) = MockStream::new(smtp);

    let err = provider
        .submit_over(
            smtp_stream,
            &submit_draft(),
            None,
            &engine_provider::HandOver::new(&engine_provider::Unrecorded),
        )
        .await
        .unwrap_err();
    assert!(
        err.requires_confirmation(),
        "ambiguity must need confirmation"
    );
    assert!(!err.is_retryable());
}

#[tokio::test]
async fn submit_over_smtp_rejects_permanently_when_no_recipient_accepts() {
    let provider = connected_provider(script(&[GREETING, LOGIN_OK])).await;
    let smtp = script(&[
        "220 mail\r\n",
        "250 OK\r\n",
        "250 2.1.0 OK\r\n",
        "550 5.1.2 no such mailbox\r\n", // the only recipient is rejected
    ]);
    let (smtp_stream, _) = MockStream::new(smtp);

    let err = provider
        .submit_over(
            smtp_stream,
            &submit_draft(),
            None,
            &engine_provider::HandOver::new(&engine_provider::Unrecorded),
        )
        .await
        .unwrap_err();
    // A permanent rejection is neither retryable nor a confirmation case.
    assert!(!err.is_retryable());
    assert!(!err.requires_confirmation());
}

#[tokio::test]
async fn submit_over_smtp_defers_retryably_on_a_transient_rejection() {
    // A 4xx on MAIL FROM is transient: the send is deferred and surfaced as retryable
    // (never filed as sent), distinct from the permanent case above.
    let provider = connected_provider(script(&[GREETING, LOGIN_OK])).await;
    let smtp = script(&[
        "220 mail\r\n",
        "250 OK\r\n",
        "451 4.3.0 mailbox busy, try again later\r\n", // transient failure on MAIL FROM
    ]);
    let (smtp_stream, _) = MockStream::new(smtp);

    let err = provider
        .submit_over(
            smtp_stream,
            &submit_draft(),
            None,
            &engine_provider::HandOver::new(&engine_provider::Unrecorded),
        )
        .await
        .unwrap_err();
    assert!(err.is_retryable(), "a 4xx must defer retryably");
    assert!(!err.requires_confirmation());
}

#[tokio::test]
async fn submit_falls_back_to_a_message_id_key_without_appenduid() {
    // APPEND succeeds but the server returns no APPENDUID → a Message-ID-derived key.
    let imap = script(&[
        GREETING,
        LOGIN_OK,
        "* LIST (\\HasNoChildren \\Sent) \"/\" \"Sent\"\r\na2 OK LIST done\r\n",
        "+ OK\r\n",
        "a3 OK APPEND completed\r\n", // no [APPENDUID]
    ]);
    let provider = connected_provider(imap).await;
    let smtp = script(&[
        "220 mail\r\n",
        "250 OK\r\n",
        "250 2.1.0 OK\r\n",
        "250 2.1.5 OK\r\n",
        "354 go ahead\r\n",
        "250 2.0.0 queued\r\n",
        "221 bye\r\n",
    ]);
    let (smtp_stream, _) = MockStream::new(smtp);

    let receipt = provider
        .submit_over(
            smtp_stream,
            &submit_draft(),
            None,
            &engine_provider::HandOver::new(&engine_provider::Unrecorded),
        )
        .await
        .unwrap();
    assert_eq!(receipt.email_key.as_str(), "sent:offline-send@host");
    assert!(receipt.sent_copy.is_filed());
}

/// **The regression.** A message was delivered and its copy then vanished: the `APPEND` that
/// files the Sent copy failed on a stale session, the error was discarded, and the receipt was
/// indistinguishable from a clean send — so the outbox recorded success, the caller reported
/// "sent", and nothing anywhere held the fact that the copy was gone.
///
/// The send must still succeed (the mail has left; failing here would re-send it), and the
/// receipt must say the copy was not filed.
#[tokio::test]
async fn a_delivered_send_whose_sent_copy_cannot_be_filed_says_so() {
    // The IMAP session is exhausted after login: every further command reads EOF, exactly
    // as a session dropped while idle behaves. No `redial` is configured on a mock-backed
    // provider, so there is no second attempt to make.
    let provider = connected_provider(script(&[GREETING, LOGIN_OK])).await;
    let smtp = script(&[
        "220 mail\r\n",
        "250 OK\r\n",
        "250 2.1.0 OK\r\n",
        "250 2.1.5 OK\r\n",
        "354 go ahead\r\n",
        "250 2.0.0 queued\r\n",
        "221 bye\r\n",
    ]);
    let (smtp_stream, smtp_recorded) = MockStream::new(smtp);

    let receipt = provider
        .submit_over(
            smtp_stream,
            &submit_draft(),
            None,
            &engine_provider::HandOver::new(&engine_provider::Unrecorded),
        )
        .await
        .expect("a delivered send is never failed for a filing error");

    assert!(
        written(&smtp_recorded).contains("MAIL FROM:<alice@test.local>"),
        "the message really was delivered: {}",
        written(&smtp_recorded)
    );
    assert!(
        !receipt.sent_copy.is_filed(),
        "the copy was not filed, and the receipt has to carry that"
    );
    let detail = receipt
        .sent_copy
        .unfiled_detail()
        .expect("an unfiled copy carries why");
    assert!(
        !detail.is_empty(),
        "the detail is the whole diagnostic trail: {detail}"
    );
    assert_eq!(receipt.message_id.as_str(), "offline-send@host");
}

/// The server's reply to the end of the message is about the message. The same reply before it is
/// about the envelope or the session: the server has not been given the message.
#[tokio::test]
async fn only_a_reply_to_the_end_of_the_message_refuses_the_message() {
    let (hello, end) = (&["220 mail\r\n", "250 OK\r\n"], "354 go ahead\r\n");
    let ok = "250 2.1.0 OK\r\n";
    for reply in ["451 4.3.0 try later\r\n", "554 5.7.1 refused\r\n"] {
        for (step, replies, of_the_message) in [
            ("MAIL FROM", vec![reply], false),
            ("RCPT TO", vec![ok, reply], false),
            ("DATA", vec![ok, ok, reply], false),
            ("the end", vec![ok, ok, end, reply], true),
        ] {
            let provider = connected_provider(script(&[GREETING, LOGIN_OK])).await;
            let (smtp, _) = MockStream::new(script(&[&hello[..], &replies].concat()));
            let hand_over = engine_provider::HandOver::new(&engine_provider::Unrecorded);
            let err = provider
                .submit_over(smtp, &submit_draft(), None, &hand_over)
                .await
                .unwrap_err();
            assert_eq!(err.refused_the_message(), of_the_message, "{step}: {err}");
            assert!(!err.requires_confirmation(), "{step}: {err}");
        }
    }
}

/// Only a 4xx or 5xx refuses the message (RFC 5321 §4.2.1). Any other reply to its end, or one that
/// cannot be read, says nothing about it: the message may be on its way.
#[tokio::test]
async fn a_reply_to_the_end_that_neither_accepts_nor_refuses_leaves_the_send_open() {
    let ok = "250 2.1.0 OK\r\n";
    let to_the_end = async |reply: &str| {
        let provider = connected_provider(script(&[GREETING, LOGIN_OK])).await;
        let go_ahead = "354 go ahead\r\n";
        let replies = ["220 mail\r\n", "250 OK\r\n", ok, ok, go_ahead, reply];
        let (smtp, _) = MockStream::new(script(&replies));
        let hand_over = engine_provider::HandOver::new(&engine_provider::Unrecorded);
        let sent = provider
            .submit_over(smtp, &submit_draft(), None, &hand_over)
            .await;
        let err = sent.unwrap_err();
        (err.refused_the_message(), err.requires_confirmation())
    };
    for reply in [
        "354 go ahead\r\n",
        "150 working\r\n",
        "334 \r\n",
        "600 what\r\n",
        "099 what\r\n",
        "queued\r\n",
        "\r\n",
        "",
        // Lines of two classes: which of them is the answer?
        "250-queued\r\n550 no\r\n",
        "550-no\r\n250 queued\r\n",
        "451-later\r\n550 no\r\n",
        "250-queued\r\n550-no\r\n250 queued\r\n",
    ] {
        assert_eq!(to_the_end(reply).await, (false, true), "{reply:?}");
    }
    for reply in [
        "421 4.3.2 closing\r\n",
        "499 later\r\n",
        "550 no\r\n",
        "599 no\r\n",
        "550-no\r\n554 not at all\r\n",
        "451-later\r\n450 later\r\n",
    ] {
        assert_eq!(to_the_end(reply).await, (true, false), "{reply:?}");
    }
}

/// Nothing about the sender's copy is left to go wrong once the message is delivered: a blind
/// copy's name that no header can carry refuses the send before the server is asked anything.
#[tokio::test]
async fn a_blind_copy_that_cannot_be_written_down_is_refused_before_the_send() {
    let provider = connected_provider(script(&[GREETING, LOGIN_OK])).await;
    let (smtp, recorded) = MockStream::new(script(&[
        "220 mail\r\n",
        "250 OK\r\n",
        "250 2.1.0 OK\r\n",
        "250 2.1.5 OK\r\n",
        "250 2.1.5 OK\r\n",
        "354 go ahead\r\n",
        "250 2.0.0 queued\r\n",
        "221 bye\r\n",
    ]));
    let draft = submit_draft().with_bcc(vec![EmailAddress::named(
        "Dave\r\nX-Other: 1",
        "dave@test.local",
    )]);
    let hand_over = engine_provider::HandOver::new(&engine_provider::Unrecorded);
    let sent = provider.submit_over(smtp, &draft, None, &hand_over).await;
    let err = sent.expect_err("the copy cannot be assembled");
    assert!(!err.requires_confirmation() && !err.is_retryable(), "{err}");
    assert_eq!(written(&recorded), "", "nothing reached the server");
    assert!(!hand_over.is_committed());
}
