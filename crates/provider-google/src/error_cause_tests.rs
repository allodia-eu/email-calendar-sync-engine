//! What a Google refusal tells a host: its status and reason, and none of its words.

use core::fmt::Write as _;

use engine_provider::{CauseCode, CauseStatus, ProviderError};

use super::*;

const HOSTILE: &str = r#"{"error":{"code":403,"message":"SECRET-MESSAGE bob@example.com","status":"Payroll for bob@example.com","errors":[{"reason":"bob@example.com","message":"SECRET-MESSAGE"}]}}"#;

/// Every text a host can read off `error`: its detail, `Display` and `Debug`, and the same of
/// each error on its `source` chain.
fn texts(error: &ProviderError) -> String {
    let mut all = format!("{} {} {error:?}", error.detail(), error);
    let mut next = std::error::Error::source(error);
    while let Some(source) = next {
        let _ = write!(all, " {source} {source:?}");
        next = source.source();
    }
    all
}

#[test]
fn a_refusal_carries_its_status_and_reason() {
    let error: ProviderError = GoogleError::status(
        404,
        r#"{"error":{"code":404,"message":"x","errors":[{"reason":"notFound"}],"status":"NOT_FOUND"}}"#,
    )
    .into();
    let cause = error.cause().expect("a cause");
    assert_eq!(cause.status(), CauseStatus::Http(404));
    assert_eq!(cause.code().map(CauseCode::as_str), Some("notFound"));
}

#[test]
fn the_canonical_status_stands_in_for_a_missing_reason() {
    let error: ProviderError = GoogleError::status(
        400,
        r#"{"error":{"code":400,"status":"FAILED_PRECONDITION"}}"#,
    )
    .into();
    assert_eq!(
        error.cause().map(ToString::to_string).as_deref(),
        Some("HTTP 400 FAILED_PRECONDITION")
    );
}

#[test]
fn an_aged_out_history_id_says_what_google_answered() {
    let body = r#"{"error":{"code":404,"errors":[{"reason":"notFound"}]}}"#;
    let error: ProviderError = GoogleError::history_expired(body).into();
    assert_eq!(
        error.cause().map(ToString::to_string).as_deref(),
        Some("HTTP 404 notFound")
    );
}

#[test]
fn a_failure_with_no_answer_has_no_cause() {
    assert!(
        ProviderError::from(GoogleError::protocol("no id"))
            .cause()
            .is_none()
    );
}

#[test]
fn no_text_a_host_can_read_holds_what_the_server_wrote() {
    let errors = [400, 401, 403, 404, 409, 410, 429, 500]
        .map(|status| GoogleError::status(status, HOSTILE))
        .into_iter()
        .chain([GoogleError::history_expired(HOSTILE)]);
    for error in errors {
        let error: ProviderError = error.into();
        let all = texts(&error);
        for leak in ["SECRET-MESSAGE", "bob", "Payroll", "example.com"] {
            assert!(!all.contains(leak), "{leak} in {all}");
        }
        assert_eq!(error.cause().and_then(|c| c.code()), None);
    }
}

#[test]
fn a_typed_json_error_does_not_echo_the_value_it_refused() {
    let refused = serde_json::from_value::<u32>(serde_json::json!("SECRET-bob@example.com"))
        .expect_err("a string is no number");
    let error: ProviderError = GoogleError::from(refused).into();
    let all = texts(&error);
    for leak in ["SECRET", "bob", "example.com"] {
        assert!(!all.contains(leak), "{leak} in {all}");
    }
    assert!(error.cause().is_none());
}

#[test]
fn a_reason_that_is_prose_falls_back_to_the_status() {
    let body = r#"{"error":{"code":403,"status":"PERMISSION_DENIED","errors":[{"reason":"bob@example.com"}]}}"#;
    let error: ProviderError = GoogleError::status(403, body).into();
    assert_eq!(
        error.cause().map(ToString::to_string).as_deref(),
        Some("HTTP 403 PERMISSION_DENIED")
    );
}

#[test]
fn the_people_error_info_reason_is_the_code_and_the_one_reader_says_it_expired() {
    let body = r#"{"error":{"code":400,"status":"FAILED_PRECONDITION","details":[{"@type":"type.googleapis.com/google.rpc.ErrorInfo","reason":"EXPIRED_SYNC_TOKEN"}]}}"#;
    let error: ProviderError = GoogleError::status(400, body).into();
    assert_eq!(
        error.cause().map(ToString::to_string).as_deref(),
        Some("HTTP 400 EXPIRED_SYNC_TOKEN")
    );
    assert!(is_expired_sync_token(body));
}
