//! A reply whose lines do not all carry one code, which RFC 5321 §4.2.1 forbids. To every command
//! the last line is the answer, whatever came before it; only the reply to the end of the message
//! is read more strictly (`provider_submit_over_tests.rs`).

use super::*;
use crate::mock::{MockStream, script, written};

/// A send to two recipients over a server that gives `replies`, and what it was sent.
async fn sent_over(replies: &[&str]) -> (ImapResult<SmtpResult>, String) {
    let (stream, recorded) = MockStream::new(script(replies));
    let to = ["bob@test.local", "carol@test.local"].map(str::to_owned);
    let hand_over = HandOver::new(&engine_provider::Unrecorded);
    let from = "alice@test.local";
    let sent = send(stream, "test.local", from, &to, b"Hi\r\n", None, &hand_over).await;
    (sent, written(&recorded))
}

const GREETING: &str = "220 mail\r\n";
const OK: &str = "250 OK\r\n";

#[tokio::test]
async fn a_mail_or_data_put_off_in_two_codes_is_put_off() {
    let later = "451-greylisted\r\n450 come back\r\n";
    for replies in [
        &[GREETING, OK, later][..],
        &[GREETING, OK, OK, OK, OK, later],
    ] {
        let (sent, _) = sent_over(replies).await;
        let disposition = sent.unwrap().disposition;
        assert!(
            matches!(disposition, Disposition::RejectedTransient(_)),
            "{disposition:?}"
        );
    }
}

#[tokio::test]
async fn a_recipient_accepted_in_two_codes_is_accepted() {
    let forwarded = "250-known\r\n251 will forward\r\n";
    let go_ahead = "354 go ahead\r\n";
    let (sent, _) = sent_over(&[GREETING, OK, OK, forwarded, OK, go_ahead, OK]).await;
    let sent = sent.unwrap();
    assert!(sent.recipients.iter().all(|to| to.accepted));
    assert_eq!(sent.disposition, Disposition::Delivered);
}

#[tokio::test]
async fn an_ehlo_refused_in_two_codes_falls_back_to_helo() {
    let refused = "500-what\r\n502 not here\r\n";
    let go_ahead = "354 go ahead\r\n";
    let (sent, commands) = sent_over(&[GREETING, refused, OK, OK, OK, OK, go_ahead, OK]).await;
    assert_eq!(sent.unwrap().disposition, Disposition::Delivered);
    assert!(commands.contains("HELO test.local\r\n"), "{commands}");
}
