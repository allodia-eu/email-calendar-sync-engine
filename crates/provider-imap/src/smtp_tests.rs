//! Offline tests for the SMTP submission conversation, over a mock stream.

use engine_core::{ids::MessageIdHeader, mail::EmailAddress};
use engine_provider::Draft;
use engine_rfc5322::assemble_message;
use time::{OffsetDateTime, macros::datetime};

use super::*;
use crate::mock::{MockStream, script, written};

fn draft(to: &[&str], body: &str) -> Draft {
    Draft::new(
        MessageIdHeader::new("smtp-test@host").unwrap(),
        EmailAddress::new("alice@test.local"),
        to.iter().map(|t| EmailAddress::new(*t)).collect(),
        "Subject line",
        body,
    )
}

/// A fixed instant so the generated `Date` header is deterministic in tests.
fn fixed_date() -> OffsetDateTime {
    datetime!(2026-06-20 12:00:00 UTC)
}

/// Assembles the message bytes for `draft` at [`fixed_date`], unwrapping (the test
/// drafts are always valid).
fn assembled(draft: &Draft) -> Vec<u8> {
    assemble_message(draft, fixed_date()).unwrap()
}

fn recipients(to: &[&str]) -> Vec<String> {
    to.iter().map(|t| (*t).to_owned()).collect()
}

#[tokio::test]
async fn send_delivers_on_a_clean_250() {
    let server = script(&[
        "220 mail ESMTP\r\n",
        "250-mail\r\n250 OK\r\n",
        "250 2.1.0 OK\r\n",
        "250 2.1.5 OK\r\n",
        "354 go ahead\r\n",
        "250 2.0.0 queued\r\n",
        "221 bye\r\n",
    ]);
    let (stream, recorded) = MockStream::new(server);
    let message = assembled(&draft(&["bob@test.local"], "hi"));

    let result = send(
        stream,
        "test.local",
        "alice@test.local",
        &recipients(&["bob@test.local"]),
        &message,
        None,
        &engine_provider::HandOver::new(&engine_provider::Unrecorded),
    )
    .await
    .unwrap();

    assert_eq!(result.disposition, Disposition::Delivered);
    assert_eq!(result.recipients.len(), 1);
    assert!(result.recipients[0].accepted);

    let sent = written(&recorded);
    assert!(sent.contains("EHLO test.local\r\n"));
    assert!(sent.contains("MAIL FROM:<alice@test.local>\r\n"));
    assert!(sent.contains("RCPT TO:<bob@test.local>\r\n"));
    assert!(sent.contains("DATA\r\n"));
    assert!(sent.contains("Message-ID: <smtp-test@host>\r\n"));
    assert!(
        sent.contains("\r\n.\r\n"),
        "the message terminates with <CRLF>.<CRLF>"
    );
    assert!(sent.contains("QUIT\r\n"));
}

#[tokio::test]
async fn send_records_per_recipient_acceptance_and_rejection() {
    // bob is accepted (250), the bogus recipient is rejected (550) — both
    // represented — and the message still goes to the accepted one.
    let server = script(&[
        "220 mail\r\n",
        "250 OK\r\n",
        "250 2.1.0 OK\r\n",
        "250 2.1.5 OK\r\n",              // RCPT bob
        "550 5.1.2 no such mailbox\r\n", // RCPT bogus
        "354 go ahead\r\n",
        "250 2.0.0 queued\r\n",
        "221 bye\r\n",
    ]);
    let (stream, _) = MockStream::new(server);
    let message = assembled(&draft(&["bob@test.local", "nope@test.local"], "hi"));

    let result = send(
        stream,
        "test.local",
        "alice@test.local",
        &recipients(&["bob@test.local", "nope@test.local"]),
        &message,
        None,
        &engine_provider::HandOver::new(&engine_provider::Unrecorded),
    )
    .await
    .unwrap();

    assert_eq!(result.disposition, Disposition::Delivered);
    assert!(result.recipients[0].accepted);
    assert!(!result.recipients[1].accepted);
    assert!(result.recipients[1].response.contains("no such mailbox"));
}

#[tokio::test]
async fn a_lost_post_data_acknowledgement_is_ambiguous() {
    // The server accepts through DATA, then the connection drops before the final
    // reply: the message may or may not have delivered → never blind-retry.
    let server = script(&[
        "220 mail\r\n",
        "250 OK\r\n",
        "250 2.1.0 OK\r\n",
        "250 2.1.5 OK\r\n",
        "354 go ahead\r\n",
        // no post-DATA reply: EOF
    ]);
    let (stream, _) = MockStream::new(server);
    let message = assembled(&draft(&["bob@test.local"], "hi"));

    let result = send(
        stream,
        "test.local",
        "alice@test.local",
        &recipients(&["bob@test.local"]),
        &message,
        None,
        &engine_provider::HandOver::new(&engine_provider::Unrecorded),
    )
    .await
    .unwrap();

    assert!(matches!(result.disposition, Disposition::Ambiguous(_)));
}

#[tokio::test]
async fn a_refused_message_is_rejected_with_its_code() {
    let server = script(&[
        "220 mail\r\n",
        "250 OK\r\n",
        "250 2.1.0 OK\r\n",
        "250 2.1.5 OK\r\n",
        "354 go ahead\r\n",
        "554-5.7.1 message refused\r\n554 5.7.1 see policy\r\n",
    ]);
    let (stream, _) = MockStream::new(server);
    let message = assembled(&draft(&["bob@test.local"], "hi"));

    let result = send(
        stream,
        "test.local",
        "alice@test.local",
        &recipients(&["bob@test.local"]),
        &message,
        None,
        &engine_provider::HandOver::new(&engine_provider::Unrecorded),
    )
    .await
    .unwrap();

    // The reply's code, and its enhanced status code; its text is the server's own.
    let Disposition::RejectedPermanent(reply) = result.disposition else {
        panic!("a 554 is a permanent refusal");
    };
    assert_eq!(
        reply.cause().map(ToString::to_string).as_deref(),
        Some("SMTP 554 5.7.1")
    );
}

#[tokio::test]
async fn a_malformed_post_data_reply_is_ambiguous_not_a_hard_error() {
    // The message bytes are already sent; a garbled final reply (no 3-digit code)
    // means we cannot tell if it delivered, so it is ambiguous — never a plain
    // (retryable/permanent) error that could double-send or wrongly report failure.
    let server = script(&[
        "220 mail\r\n",
        "250 OK\r\n",
        "250 2.1.0 OK\r\n",
        "250 2.1.5 OK\r\n",
        "354 go ahead\r\n",
        "garbled not-a-code\r\n", // post-DATA reply with no parseable code
    ]);
    let (stream, _) = MockStream::new(server);
    let message = assembled(&draft(&["bob@test.local"], "hi"));

    let result = send(
        stream,
        "test.local",
        "alice@test.local",
        &recipients(&["bob@test.local"]),
        &message,
        None,
        &engine_provider::HandOver::new(&engine_provider::Unrecorded),
    )
    .await
    .unwrap();
    assert!(matches!(result.disposition, Disposition::Ambiguous(_)));
}

#[tokio::test]
async fn send_rejects_a_recipient_address_carrying_crlf() {
    // A recipient address with CRLF must be rejected before any command is written,
    // so it cannot inject an SMTP command.
    let (stream, recorded) = MockStream::new(script(&["220 mail\r\n"]));
    let message = assembled(&draft(&["bob@test.local"], "hi"));
    let err = send(
        stream,
        "test.local",
        "alice@test.local",
        &recipients(&["bob@test.local>\r\nRCPT TO:<attacker@evil.example"]),
        &message,
        None,
        &engine_provider::HandOver::new(&engine_provider::Unrecorded),
    )
    .await
    .unwrap_err();
    assert_eq!(
        err.failure_class(),
        engine_core::error::FailureClass::Permanent
    );
    // Nothing was written — the validation happens before the conversation starts.
    assert_eq!(written(&recorded), "");
}

#[tokio::test]
async fn all_recipients_rejected_skips_data_and_is_permanent() {
    let server = script(&[
        "220 mail\r\n",
        "250 OK\r\n",
        "250 2.1.0 OK\r\n",
        "550 5.1.2 no such mailbox\r\n",
    ]);
    let (stream, recorded) = MockStream::new(server);
    let message = assembled(&draft(&["nope@test.local"], "hi"));

    let result = send(
        stream,
        "test.local",
        "alice@test.local",
        &recipients(&["nope@test.local"]),
        &message,
        None,
        &engine_provider::HandOver::new(&engine_provider::Unrecorded),
    )
    .await
    .unwrap();

    let Disposition::RejectedPermanent(reply) = &result.disposition else {
        panic!("a permanent rejection: {:?}", result.disposition);
    };
    // The reply of the recipient the server refused, by code and enhanced code, not its words.
    assert_eq!(
        reply.cause().map(ToString::to_string).as_deref(),
        Some("SMTP 550 5.1.2")
    );
    assert!(!result.recipients[0].accepted);
    // No DATA is sent when nobody accepted.
    assert!(!written(&recorded).contains("DATA\r\n"));
}

#[tokio::test]
async fn a_mail_from_rejection_is_classified_without_recipients() {
    let server = script(&["220 mail\r\n", "250 OK\r\n", "451 4.7.1 try later\r\n"]);
    let (stream, _) = MockStream::new(server);
    let message = assembled(&draft(&["bob@test.local"], "hi"));

    let result = send(
        stream,
        "test.local",
        "alice@test.local",
        &recipients(&["bob@test.local"]),
        &message,
        None,
        &engine_provider::HandOver::new(&engine_provider::Unrecorded),
    )
    .await
    .unwrap();

    // 4xx is transient (retryable), and no recipient phase ran.
    assert!(matches!(
        result.disposition,
        Disposition::RejectedTransient(_)
    ));
    assert_eq!(result.recipients, []);
}

#[tokio::test]
async fn send_falls_back_to_helo_when_ehlo_is_refused() {
    let server = script(&[
        "220 mail\r\n",
        "502 EHLO not supported\r\n", // EHLO refused
        "250 OK\r\n",                 // HELO accepted
        "250 2.1.0 OK\r\n",
        "250 2.1.5 OK\r\n",
        "354 go ahead\r\n",
        "250 2.0.0 queued\r\n",
        "221 bye\r\n",
    ]);
    let (stream, recorded) = MockStream::new(server);
    let message = assembled(&draft(&["bob@test.local"], "hi"));

    let result = send(
        stream,
        "test.local",
        "alice@test.local",
        &recipients(&["bob@test.local"]),
        &message,
        None,
        &engine_provider::HandOver::new(&engine_provider::Unrecorded),
    )
    .await
    .unwrap();

    assert_eq!(result.disposition, Disposition::Delivered);
    assert!(written(&recorded).contains("HELO test.local\r\n"));
}

#[tokio::test]
async fn data_refused_is_a_rejection() {
    let server = script(&[
        "220 mail\r\n",
        "250 OK\r\n",
        "250 2.1.0 OK\r\n",
        "250 2.1.5 OK\r\n",
        "554 5.7.1 no DATA for you\r\n", // DATA refused (not 354)
    ]);
    let (stream, _) = MockStream::new(server);
    let message = assembled(&draft(&["bob@test.local"], "hi"));

    let result = send(
        stream,
        "test.local",
        "alice@test.local",
        &recipients(&["bob@test.local"]),
        &message,
        None,
        &engine_provider::HandOver::new(&engine_provider::Unrecorded),
    )
    .await
    .unwrap();
    assert!(matches!(
        result.disposition,
        Disposition::RejectedPermanent(_)
    ));
}

#[tokio::test]
async fn a_bad_greeting_or_malformed_reply_errors() {
    // A non-220 greeting is a protocol error, not a delivery outcome.
    let (stream, _) = MockStream::new(script(&["554 go away\r\n"]));
    let message = assembled(&draft(&["bob@test.local"], "hi"));
    let err = send(
        stream,
        "test.local",
        "alice@test.local",
        &recipients(&["bob@test.local"]),
        &message,
        None,
        &engine_provider::HandOver::new(&engine_provider::Unrecorded),
    )
    .await
    .unwrap_err();
    assert_eq!(
        err.failure_class(),
        engine_core::error::FailureClass::Permanent
    );

    // A reply without a 3-digit code is malformed.
    let (stream, _) = MockStream::new(script(&["xx not a code\r\n"]));
    assert!(
        send(
            stream,
            "test.local",
            "alice@test.local",
            &recipients(&["bob@test.local"]),
            &message,
            None,
            &engine_provider::HandOver::new(&engine_provider::Unrecorded),
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn an_endless_multiline_reply_is_capped() {
    // A server that never terminates its multiline reply (`NNN-...` forever) must be
    // bounded, not hang the submission or grow the joined text without limit.
    let server = "220-still going\r\n".repeat(300).into_bytes();
    let (stream, _) = MockStream::new(server);
    let message = assembled(&draft(&["bob@test.local"], "hi"));
    let err = send(
        stream,
        "test.local",
        "alice@test.local",
        &recipients(&["bob@test.local"]),
        &message,
        None,
        &engine_provider::HandOver::new(&engine_provider::Unrecorded),
    )
    .await
    .unwrap_err();
    assert_eq!(
        err.failure_class(),
        engine_core::error::FailureClass::Permanent
    );
}
