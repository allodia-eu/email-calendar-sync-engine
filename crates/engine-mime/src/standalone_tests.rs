use engine_core::{
    mail::{EmailAddress, Importance},
    raw::RawMime,
};

use super::read_message;
use crate::extract_attachment;

fn read(bytes: &[u8]) -> Option<super::StandaloneMessage> {
    read_message(&RawMime::new(bytes))
}

const PLAIN: &[u8] = b"From: Sam Example <sam@example.com>\r\n\
    Sender: Office <office@example.com>\r\n\
    Reply-To: replies@example.com\r\n\
    To: Kim <kim@example.org>, lee@example.org\r\n\
    Cc: Team: one@example.net, two@example.net;\r\n\
    Bcc: hidden@example.net\r\n\
    Subject: Quarterly\r\n figures\r\n\
    Date: Tue, 01 Dec 2026 09:30:00 +0100\r\n\
    Message-ID: <id-1@example.com>\r\n\
    In-Reply-To: <id-0@example.com>\r\n\
    References: <id-a@example.com> <id-0@example.com>\r\n\
    Content-Type: text/plain; charset=utf-8\r\n\r\n\
    The figures are attached.\r\n";

#[test]
fn a_plain_message_reads_its_whole_envelope() {
    let message = read(PLAIN).expect("a message");
    let envelope = &message.envelope;
    assert_eq!(
        envelope.from,
        [EmailAddress::named("Sam Example", "sam@example.com")]
    );
    assert_eq!(
        envelope.sender,
        [EmailAddress::named("Office", "office@example.com")]
    );
    assert_eq!(
        envelope.reply_to,
        [EmailAddress::new("replies@example.com")]
    );
    assert_eq!(
        envelope.to,
        [
            EmailAddress::named("Kim", "kim@example.org"),
            EmailAddress::new("lee@example.org"),
        ]
    );
    assert_eq!(
        envelope.cc,
        [
            EmailAddress::new("one@example.net"),
            EmailAddress::new("two@example.net"),
        ],
        "a group is flattened into its members"
    );
    assert_eq!(envelope.bcc, [EmailAddress::new("hidden@example.net")]);
    assert_eq!(envelope.subject.as_deref(), Some("Quarterly figures"));
    let ids = |list: &[engine_core::ids::MessageIdHeader]| {
        list.iter()
            .map(|id| id.as_str().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&envelope.message_id), ["id-1@example.com"]);
    assert_eq!(ids(&envelope.in_reply_to), ["id-0@example.com"]);
    assert_eq!(
        ids(&envelope.references),
        ["id-a@example.com", "id-0@example.com"]
    );
    assert_eq!(envelope.importance, Importance::Normal);
    assert_eq!(
        message.sent_at.map(|at| at.to_string()).as_deref(),
        Some("2026-12-01T08:30:00Z")
    );
    assert_eq!(
        message.body.plain().map(str::trim),
        Some("The figures are attached.")
    );
    assert_eq!(message.body.html(), None);
    assert_eq!(message.attachments, []);
    assert_eq!(message.inline_parts, []);
}

#[test]
fn encoded_words_in_the_subject_and_names_are_decoded() {
    let message = read(
        b"From: =?UTF-8?Q?Ren=C3=A9e?= <renee@example.com>\r\n\
          Subject: =?iso-8859-1?Q?Caf=E9_=96_menu?=\r\n\r\nbody\r\n",
    )
    .expect("a message");
    assert_eq!(message.envelope.subject.as_deref(), Some("Café – menu"));
    assert_eq!(
        message.envelope.from,
        [EmailAddress::named("Renée", "renee@example.com")]
    );
}

#[test]
fn importance_is_read_by_the_engine_rule() {
    let high = read(b"From: a@example.com\r\nImportance: high\r\n\r\nbody").expect("a message");
    assert_eq!(high.envelope.importance, Importance::High);
    let low = read(b"From: a@example.com\r\nX-Priority: 5 (Lowest)\r\n\r\nbody").expect("message");
    assert_eq!(low.envelope.importance, Importance::Low);
}

#[test]
fn a_message_without_a_date_still_opens_undated() {
    let message = read(b"From: a@example.com\r\nSubject: draft\r\n\r\nbody").expect("a message");
    assert_eq!(message.sent_at, None);
    let unreadable = read(b"From: a@example.com\r\nDate: someday\r\n\r\nbody").expect("message");
    assert_eq!(unreadable.sent_at, None);
}

#[test]
fn a_date_alone_is_enough_to_be_a_message() {
    let message = read(b"Date: Tue, 01 Dec 2026 09:30:00 +0000\r\n\r\nbody").expect("a message");
    assert_eq!(message.envelope.from, []);
}

#[test]
fn an_html_message_keeps_its_cid_image_as_an_inline_part_not_a_file() {
    let message = read(
        b"From: a@example.com\r\n\
          Content-Type: multipart/related; boundary=\"b\"\r\n\r\n\
          --b\r\nContent-Type: text/html\r\n\r\n<p><img src=\"cid:logo@example.com\"></p>\r\n\
          --b\r\nContent-Type: image/png\r\nContent-ID: <logo@example.com>\r\n\
          Content-Transfer-Encoding: base64\r\n\r\naGVsbG8=\r\n\
          --b--\r\n",
    )
    .expect("a message");
    assert!(
        message
            .body
            .html()
            .is_some_and(|html| html.contains("cid:logo@example.com"))
    );
    assert_eq!(message.inline_parts.len(), 1);
    assert_eq!(message.inline_parts[0].content_id(), "logo@example.com");
    assert_eq!(message.inline_parts[0].bytes(), b"hello");
    assert_eq!(message.attachments, []);
}

#[test]
fn attachments_are_listed_and_decode_from_the_same_bytes() {
    let raw = RawMime::new(
        b"From: a@example.com\r\n\
          Content-Type: multipart/mixed; boundary=\"m\"\r\n\r\n\
          --m\r\nContent-Type: text/plain\r\n\r\nsee attached\r\n\
          --m\r\nContent-Type: application/pdf\r\n\
          Content-Disposition: attachment; filename=\"report.pdf\"\r\n\
          Content-Transfer-Encoding: base64\r\n\r\naGVsbG8=\r\n--m--\r\n"
            .as_slice(),
    );
    let message = read_message(&raw).expect("a message");
    assert_eq!(message.attachments.len(), 1);
    let listed = &message.attachments[0];
    assert_eq!(listed.file_name(), "report.pdf");
    let content = extract_attachment(&raw, listed.id()).expect("decodes");
    assert_eq!(content.bytes(), b"hello");
}

#[test]
fn a_forwarded_message_is_one_attachment_and_lends_nothing_to_the_envelope() {
    let message = read(
        b"From: outer@example.com\r\nSubject: Fwd: inner\r\n\
          Content-Type: multipart/mixed; boundary=\"m\"\r\n\r\n\
          --m\r\nContent-Type: text/plain\r\n\r\nforwarding\r\n\
          --m\r\nContent-Type: message/rfc822\r\n\r\n\
          From: inner@example.com\r\nSubject: inner\r\n\
          Content-Type: multipart/mixed; boundary=\"n\"\r\n\r\n\
          --n\r\nContent-Type: text/plain\r\n\r\ninner body\r\n\
          --n\r\nContent-Type: application/zip\r\n\
          Content-Disposition: attachment; filename=\"inner.zip\"\r\n\r\nzip\r\n--n--\r\n\
          --m--\r\n",
    )
    .expect("a message");
    assert_eq!(
        message.envelope.from,
        [EmailAddress::new("outer@example.com")]
    );
    assert_eq!(message.envelope.subject.as_deref(), Some("Fwd: inner"));
    assert_eq!(message.attachments.len(), 1, "{:?}", message.attachments);
    assert_eq!(message.attachments[0].media_type(), "message/rfc822");
}

#[test]
fn bytes_that_are_not_a_message_are_refused() {
    // A PNG and a PDF as their files begin, an empty file, and prose with a colon in it.
    let png: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0";
    let pdf: &[u8] =
        b"%PDF-1.7\r\n%\xe2\xe3\xcf\xd3\r\n1 0 obj\r\n<< /Type /Catalog >>\r\nendobj\r\n";
    let prose: &[u8] = b"Dear Sam,\n\nNote: the meeting moved.\n\nKim\n";
    for bytes in [png, pdf, b"".as_slice(), prose] {
        assert_eq!(read(bytes), None, "{:?}", String::from_utf8_lossy(bytes));
    }
}

#[test]
fn hostile_input_never_panics() {
    let _ = read(b"\xff\xfe\x00From: \x01<<<@>>>\r\n\r\n");
    let _ =
        read(b"From: a@example.com\r\nContent-Type: multipart/mixed; boundary=\"x\"\r\n\r\n--x");
    let _ = read(b"From:\r\nTo: ,,,;;;\r\nReferences: <\r\nDate: 99 Foo 99999\r\n\r\n");
}
