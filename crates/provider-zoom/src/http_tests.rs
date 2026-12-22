//! [`ZoomMeetings`] over its real reqwest path, against a scripted server answering with the
//! fixtures.

use engine_core::{calendar::ConferenceUri, error::FailureClass};
use engine_http::test_server::{reply, scripted, user_agent};
use engine_provider::{FixedCredential, MeetingKey};
use serde_json::json;

use super::*;

const CREATED: &str = include_str!("../tests/fixtures/zoom-meeting-created.json");
const USER: &str = include_str!("../tests/fixtures/zoom-user-me.json");
const JOIN: &str = "https://zoom.us/j/85746065432?pwd=Xk9mQ2RtYk1aR1VvZz09.1";

fn zoom(base: &str) -> ZoomMeetings {
    let source = Arc::new(FixedCredential::unique(Credential::bearer("access-token")));
    ZoomMeetings::with_base(
        base,
        source,
        &TlsClientConfig::default(),
        &RetryConfig::default(),
        &user_agent(),
    )
    .unwrap()
}

fn request() -> MeetingRequest {
    MeetingRequest {
        key: MeetingKey::new("k5x2q7m4n9b3v8c1z6l0p2w4r7").unwrap(),
        title: "Review".into(),
        start: "2026-09-14T09:00:00Z".parse().unwrap(),
        end: "2026-09-14T09:30:00Z".parse().unwrap(),
    }
}

fn json_reply(status: &str, body: &str) -> String {
    reply(status, "application/json", body)
}

fn no_content() -> String {
    "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n".to_owned()
}

fn joined(link: &str) -> Conference {
    let uri = ConferenceUri::parse(link).unwrap();
    Conference {
        key: engine_core::calendar::ConferenceKey::new(uri.as_str()),
        service: Some(ConferenceService::Zoom),
        origin: engine_core::calendar::ConferenceOrigin::Attached,
        entry_points: vec![engine_core::calendar::EntryPoint::at(uri)],
        label: None,
        meeting_id: None,
        notes: None,
    }
}

/// The JSON body of a captured request.
fn body(request: &str) -> Value {
    serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap()
}

#[tokio::test]
async fn a_meeting_is_made_for_the_signed_in_user_with_the_token() {
    let (server, seen) = scripted(vec![json_reply("201 Created", CREATED)]);
    let zoom = zoom(&server);
    assert_eq!(zoom.service(), ConferenceService::Zoom);
    let meeting = zoom.create_meeting(&request()).await.unwrap();
    assert_eq!(meeting.key.as_str(), JOIN);

    let seen = seen.lock().unwrap();
    let create = &seen[0];
    assert!(
        create.starts_with("POST /v2/users/me/meetings "),
        "{create}"
    );
    assert_eq!(
        engine_http::test_server::authorization(create).as_deref(),
        Some("Bearer access-token")
    );
    assert_eq!(
        body(create),
        json!({ "topic": "Review", "type": 2, "start_time": "2026-09-14T09:00:00Z", "duration": 30 })
    );
}

#[tokio::test]
async fn a_meeting_is_deleted_by_the_id_in_its_link() {
    let (server, seen) = scripted(vec![no_content()]);
    zoom(&server).delete_meeting(&joined(JOIN)).await.unwrap();
    let seen = seen.lock().unwrap();
    assert!(
        seen[0].starts_with("DELETE /v2/meetings/85746065432 "),
        "{}",
        seen[0]
    );
}

#[tokio::test]
async fn a_meeting_already_gone_is_deleted() {
    let gone = json_reply(
        "404 Not Found",
        r#"{"code":3001,"message":"Meeting does not exist"}"#,
    );
    let (server, _) = scripted(vec![gone]);
    zoom(&server).delete_meeting(&joined(JOIN)).await.unwrap();
}

#[tokio::test]
async fn a_link_elsewhere_is_never_sent() {
    let (server, seen) = scripted(vec![]);
    let err = zoom(&server)
        .delete_meeting(&joined("https://meet.example.org/j/85746065432"))
        .await
        .unwrap_err();
    assert_eq!(err.class(), FailureClass::InvalidState);
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_signed_in_user_is_read() {
    let (server, seen) = scripted(vec![json_reply("200 OK", USER)]);
    let address = zoom(&server).signed_in_as().await.unwrap();
    assert_eq!(address, "host@example.com");
    assert!(seen.lock().unwrap()[0].starts_with("GET /v2/users/me "));
}

#[tokio::test]
async fn a_refused_token_is_an_authentication_failure() {
    let refused = json_reply(
        "401 Unauthorized",
        r#"{"code":124,"message":"Invalid access token."}"#,
    );
    let (server, _) = scripted(vec![refused.clone(), refused]);
    let err = zoom(&server).create_meeting(&request()).await.unwrap_err();
    assert_eq!(err.class(), FailureClass::Authentication);
}

#[tokio::test]
async fn a_grant_without_the_scope_is_refused_for_good() {
    let scope = json_reply(
        "400 Bad Request",
        r#"{"code":4711,"message":"Invalid access token, does not contain scopes:[meeting:write:meeting]."}"#,
    );
    let (server, _) = scripted(vec![scope]);
    let err = zoom(&server).create_meeting(&request()).await.unwrap_err();
    assert_eq!(err.class(), FailureClass::Permanent);
    assert_eq!(err.detail(), "Zoom HTTP 400 (code 4711)");
}

#[test]
fn a_root_that_is_no_web_address_is_refused() {
    let source = Arc::new(FixedCredential::unique(Credential::bearer("t")));
    let err = ZoomMeetings::with_base(
        "ftp://api.example.com",
        source,
        &TlsClientConfig::default(),
        &RetryConfig::default(),
        &user_agent(),
    )
    .unwrap_err();
    assert_eq!(err.class(), FailureClass::InvalidState);
}

#[tokio::test]
async fn a_password_is_never_sent_to_zoom() {
    let (server, seen) = scripted(vec![]);
    let source = Arc::new(FixedCredential::unique(Credential::password(
        "ada", "secret",
    )));
    let zoom = ZoomMeetings::with_base(
        &server,
        source,
        &TlsClientConfig::default(),
        &RetryConfig::default(),
        &user_agent(),
    )
    .unwrap();
    let err = zoom.create_meeting(&request()).await.unwrap_err();
    assert_eq!(err.class(), FailureClass::Permanent);
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_server_that_closes_without_answering_may_have_made_the_meeting() {
    let (server, _) = scripted(vec![String::new()]);
    let err = zoom(&server).create_meeting(&request()).await.unwrap_err();
    assert!(err.requires_confirmation(), "{err}");
    assert!(!err.detail().contains("85746065432"), "{}", err.detail());
}

#[tokio::test]
async fn an_unknown_user_and_an_answer_that_is_no_json_are_refused() {
    let gone = json_reply(
        "404 Not Found",
        r#"{"code":1001,"message":"User does not exist"}"#,
    );
    let (server, _) = scripted(vec![gone.clone(), gone]);
    let unknown = zoom(&server);
    assert_eq!(
        unknown
            .create_meeting(&request())
            .await
            .unwrap_err()
            .class(),
        FailureClass::Permanent
    );
    assert_eq!(
        unknown.signed_in_as().await.unwrap_err().class(),
        FailureClass::Permanent
    );

    let (server, _) = scripted(vec![
        reply("200 OK", "text/html", "<html></html>"),
        "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n".to_owned(),
    ]);
    let zoom = zoom(&server);
    assert!(
        zoom.signed_in_as()
            .await
            .unwrap_err()
            .detail()
            .contains("without JSON")
    );
    assert!(
        zoom.signed_in_as()
            .await
            .unwrap_err()
            .detail()
            .contains("without an address")
    );
}

#[test]
fn the_client_names_its_root_and_nothing_it_sends() {
    let source = Arc::new(FixedCredential::unique(Credential::bearer("access-token")));
    let zoom = ZoomMeetings::from_credential_source(
        source,
        &TlsClientConfig::default(),
        &RetryConfig::default(),
        &user_agent(),
    )
    .unwrap();
    let shown = format!("{zoom:?}");
    assert!(shown.contains("https://api.zoom.us"), "{shown}");
    assert!(!shown.contains("access-token"), "{shown}");
}

/// A meeting may have been made, or deleted, where no answer refuses it: repeating a creation
/// makes a second one, so it is never offered as a plain retry.
#[tokio::test]
async fn an_answer_that_refuses_nothing_leaves_a_meeting_unconfirmed() {
    for (answer, unconfirmed) in [
        (String::new(), true),
        (json_reply("500 Internal Server Error", "{}"), true),
        (json_reply("503 Service Unavailable", "{}"), true),
        (json_reply("201 Created", r#"{"id":1}"#), true),
        (json_reply("201 Created", "not json"), true),
        (
            json_reply("429 Too Many Requests\r\nRetry-After: 3600", "{}"),
            false,
        ),
    ] {
        let (server, seen) = scripted(vec![answer.clone(), answer.clone()]);
        let err = zoom(&server).create_meeting(&request()).await.unwrap_err();
        assert_eq!(err.requires_confirmation(), unconfirmed, "{answer}: {err}");
        if unconfirmed {
            assert_eq!(seen.lock().unwrap().len(), 1, "{answer}");
        }
    }
    let (server, _) = scripted(vec![json_reply("500 Internal Server Error", "{}")]);
    let err = zoom(&server).delete_meeting(&joined(JOIN)).await;
    assert!(err.unwrap_err().requires_confirmation());
    let (server, _) = scripted(vec![json_reply("500 Internal Server Error", "{}")]);
    let err = zoom(&server).signed_in_as().await.unwrap_err();
    assert_eq!(
        err.class(),
        FailureClass::Retryable,
        "a read is asked again"
    );
}
