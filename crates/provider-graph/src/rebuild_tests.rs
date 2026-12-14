//! Offline tests for the rebuild: the Graph shape of a meeting message Exchange cannot convert,
//! served by the fixture-routing fake.

use engine_core::{
    ids::{AccountId, MailboxId, MessageId},
    mail::Message,
    membership::Memberships,
};
use engine_provider::{LeftOut, Provider};
use serde_json::{Value, json as jval};

use super::*;
use crate::test_support::{fake_client, fake_client_logged, json};

const MESSAGE: &str = include_str!("../tests/fixtures/mail/rebuild/meeting_message.json");
const ATTACHMENTS: &str = include_str!("../tests/fixtures/mail/rebuild/meeting_attachments.json");
const INVITE: &str = include_str!("../tests/fixtures/mail/rebuild/invite.ics");
const MIXED: &str = include_str!("../tests/fixtures/mail/rebuild/mixed_attachments.json");
const INLINE: &str = include_str!("../tests/fixtures/mail/rebuild/inline_attachment.json");

fn account() -> AccountId {
    AccountId::try_from("acct-1").unwrap()
}

fn message() -> Message {
    Message::new(
        MessageId::try_from("MSG-1").unwrap(),
        Memberships::of_one(MailboxId::try_from("folder").unwrap()),
    )
}

fn text(value: &str) -> Value {
    Value::String(value.to_owned())
}

fn meeting_routes() -> Vec<(&'static str, Value)> {
    vec![
        ("ATT-ICS/$value", text(INVITE)),
        ("ATT-LOG/$value", text("log text")),
        ("/attachments?$select", json(ATTACHMENTS)),
        ("/messages/MSG-1?$select", json(MESSAGE)),
    ]
}

async fn rebuilt(routes: Vec<(&'static str, Value)>) -> ProviderResult<RebuiltSource> {
    let provider = GraphProvider::new(fake_client(routes), MailboxId::try_from("folder").unwrap());
    provider
        .message_rebuilder()
        .expect("Graph rebuilds")
        .rebuild_message_source(&account(), &message())
        .await
}

fn source(rebuilt: &RebuiltSource) -> String {
    String::from_utf8_lossy(rebuilt.mime().as_bytes()).into_owned()
}

#[tokio::test]
async fn a_meeting_message_is_rebuilt_from_its_fields_with_the_invitation_as_its_calendar_part() {
    let rebuilt = rebuilt(meeting_routes()).await.unwrap();
    let mime = source(&rebuilt);
    for line in [
        "Message-ID: <meeting-1@example.net>",
        "In-Reply-To: <earlier-2@example.net>",
        "References: <earlier-1@example.net> <earlier-2@example.net>",
        "Date: Mon, 02 Mar 2026 09:15:00 +0000",
        "method=REQUEST",
        "notes.log",
        "Importance: high",
    ] {
        assert!(mime.contains(line), "{line} is missing from {mime}");
    }
    // The iCalendar object travels whole, as the part's base64.
    let crlf = INVITE.replace("\r\n", "\n").replace('\n', "\r\n");
    let first_line = engine_rfc5322::base64_encode(&crlf.as_bytes()[..57]);
    assert!(mime.contains(&first_line), "{mime}");
    // The invitation is the message's iMIP part, not a second, plain attachment.
    assert!(!mime.contains("invite.ics"), "{mime}");
    assert!(
        !mime.contains("Received:"),
        "transport headers are not rebuilt"
    );
    assert_eq!(rebuilt.left_out(), [LeftOut::TransportHeaders]);
}

#[tokio::test]
async fn an_empty_body_falls_back_to_the_part_unique_to_the_message() {
    let mut message = json(MESSAGE);
    message["uniqueBody"] = jval!({ "contentType": "text", "content": "Only the unique text" });
    let rebuilt = rebuilt(vec![
        ("/attachments?$select", jval!({ "value": [] })),
        ("/messages/MSG-1?$select", message),
    ])
    .await
    .unwrap();
    assert!(source(&rebuilt).contains("Only the unique text"));
}

#[tokio::test]
async fn an_html_body_keeps_its_html_and_gets_a_text_alternative() {
    let mut message = json(MESSAGE);
    message["body"] = jval!({ "contentType": "html", "content": "<p>Hello <b>there</b></p>" });
    let rebuilt = rebuilt(vec![
        ("/attachments?$select", jval!({ "value": [] })),
        ("/messages/MSG-1?$select", message),
    ])
    .await
    .unwrap();
    let mime = source(&rebuilt);
    assert!(mime.contains("<p>Hello <b>there</b></p>"), "{mime}");
    assert!(
        mime.contains("text/plain") && mime.contains("Hello there"),
        "{mime}"
    );
}

#[tokio::test]
async fn message_and_link_attachments_are_left_out_and_said_so_and_an_inline_one_keeps_its_cid() {
    let rebuilt = rebuilt(vec![
        ("ATT-IMG/$value", text("png bytes")),
        ("/attachments/ATT-IMG", json(INLINE)),
        ("/attachments?$select", json(MIXED)),
        ("/messages/MSG-1?$select", json(MESSAGE)),
    ])
    .await
    .unwrap();
    assert_eq!(
        rebuilt.left_out(),
        [
            LeftOut::TransportHeaders,
            LeftOut::ItemAttachment,
            LeftOut::ReferenceAttachment
        ]
    );
    let mime = source(&rebuilt);
    assert!(mime.contains("Content-ID: <logo@example.net>"), "{mime}");
    assert!(
        !mime.contains("Forwarded") && !mime.contains("Shared file"),
        "{mime}"
    );
}

#[tokio::test]
async fn a_message_with_no_sender_or_no_message_id_cannot_be_rebuilt() {
    for key in ["from", "internetMessageId"] {
        let mut message = json(MESSAGE);
        message.as_object_mut().unwrap().remove(key);
        let err = rebuilt(vec![
            ("/attachments?$select", jval!({ "value": [] })),
            ("/messages/MSG-1?$select", message),
        ])
        .await
        .unwrap_err();
        assert!(err.is_item_unavailable(), "{key}: {err}");
    }
}

#[tokio::test]
async fn the_requests_name_no_property_list_graph_refuses() {
    let (client, _, requests) = fake_client_logged(
        meeting_routes()
            .into_iter()
            .map(|(key, answer)| (key, Ok(answer)))
            .collect(),
    );
    rebuild(&client, message().id.key()).await.unwrap();
    let urls: Vec<String> = requests
        .lock()
        .unwrap()
        .iter()
        .map(|r| r.1.clone())
        .collect();
    assert_eq!(
        urls.len(),
        2,
        "the message and its attachment list: {urls:?}"
    );
    for url in &urls {
        // A `$select` naming `contentId` on `attachments`, and an `$expand` with its own
        // `$select`, are both answered `400 BadRequest`.
        assert!(
            !url.contains("contentId") && !url.contains("$expand"),
            "{url}"
        );
    }
}

#[tokio::test]
async fn the_plain_fetch_never_rebuilds() {
    let failing = (
        500,
        jval!({ "error": { "code": "ErrorMimeContentConversionFailed" } }),
    );
    let (client, _, requests) = crate::test_support::fake_client_logged(vec![
        ("/$value", Err(failing)),
        ("/attachments?$select", Ok(json(ATTACHMENTS))),
        ("/messages/MSG-1?$select", Ok(json(MESSAGE))),
    ]);
    let provider = GraphProvider::new(client, MailboxId::try_from("folder").unwrap());
    let err = provider
        .fetch_message_source(&account(), &message())
        .await
        .unwrap_err();
    assert!(err.is_unconvertible_source() && !err.is_item_unavailable());
    assert!(
        requests.lock().unwrap().is_empty(),
        "no message or attachment read: only the `$value` was asked"
    );
}

#[tokio::test]
async fn an_item_whose_source_is_a_vcard_is_not_a_message() {
    // A contact Exchange lists among a folder's messages answers `$value` 200 with its vCard.
    let vcard = "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Example\r\nEND:VCARD\r\n";
    let provider = GraphProvider::new(
        crate::test_support::fake_client(vec![(
            "/$value",
            serde_json::Value::String(vcard.to_owned()),
        )]),
        MailboxId::try_from("folder").unwrap(),
    );
    let err = provider
        .fetch_message_source(&account(), &message())
        .await
        .unwrap_err();
    assert!(err.is_not_a_message() && !err.is_item_unavailable());
}

#[tokio::test]
async fn a_message_source_is_not_mistaken_for_a_vcard() {
    let mime = "BEGIN: here\r\nFrom: a@example.com\r\n\r\nBody\r\n";
    let provider = GraphProvider::new(
        crate::test_support::fake_client(vec![(
            "/$value",
            serde_json::Value::String(mime.to_owned()),
        )]),
        MailboxId::try_from("folder").unwrap(),
    );
    let raw = provider
        .fetch_message_source(&account(), &message())
        .await
        .unwrap();
    assert_eq!(raw.as_bytes(), mime.as_bytes());
}

fn attachment(kind: &str, id: &str) -> Value {
    jval!({ "@odata.type": format!("#microsoft.graph.{kind}"), "id": id, "name": id,
        "contentType": "text/plain", "isInline": false })
}

#[tokio::test]
async fn what_was_left_out_is_named_once_however_the_attachments_interleave() {
    let listing = jval!({ "value": [
        attachment("itemAttachment", "A"),
        attachment("referenceAttachment", "B"),
        attachment("itemAttachment", "C"),
    ] });
    let rebuilt = rebuilt(vec![
        ("/attachments?$select", listing),
        ("/messages/MSG-1?$select", json(MESSAGE)),
    ])
    .await
    .unwrap();
    assert_eq!(
        rebuilt.left_out(),
        [
            LeftOut::TransportHeaders,
            LeftOut::ItemAttachment,
            LeftOut::ReferenceAttachment
        ]
    );
}

#[tokio::test]
async fn the_attachment_listing_is_followed_to_its_last_page() {
    let first = jval!({
        "value": [attachment("fileAttachment", "ATT-ONE")],
        "@odata.nextLink": "https://graph.test/v1.0/users/u/messages/MSG-1/attachments?$skiptoken=T"
    });
    let second = jval!({ "value": [attachment("fileAttachment", "ATT-TWO")] });
    let rebuilt = rebuilt(vec![
        ("ATT-ONE/$value", text("one")),
        ("ATT-TWO/$value", text("two")),
        ("$skiptoken=T", second),
        ("/attachments?$select", first),
        ("/messages/MSG-1?$select", json(MESSAGE)),
    ])
    .await
    .unwrap();
    let mime = source(&rebuilt);
    assert!(
        mime.contains("ATT-ONE") && mime.contains("ATT-TWO"),
        "{mime}"
    );
}

#[test]
fn a_vcard_or_icalendar_object_is_not_mail_whatever_its_case_or_bom() {
    for source in [
        &b"BEGIN:VCARD\r\nVERSION:3.0\r\n"[..],
        b"begin:vcalendar\r\nVERSION:2.0\r\n",
        b"\xEF\xBB\xBFBEGIN:VCARD\r\n",
        b"\r\nBegin:VCalendar\r\n",
    ] {
        assert!(crate::fetch::is_not_mail(source), "{source:?}");
    }
    for source in [
        &b"BEGIN: here\r\nFrom: a@example.com\r\n"[..],
        b"BEGIN:V\r\n",
        b"Subject: BEGIN:VCARD\r\n\r\n",
        b"",
    ] {
        assert!(!crate::fetch::is_not_mail(source), "{source:?}");
    }
}
