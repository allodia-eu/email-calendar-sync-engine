//! What a Graph refusal tells a host: its status and code, and none of its words.

use core::fmt::Write as _;

use engine_provider::{CauseCode, CauseStatus, ProviderError};

use super::*;

const HOSTILE: &str = r#"{"error":{"code":"Payroll for bob@example.com","message":"SECRET-MESSAGE bob@example.com"}}"#;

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
fn a_refusal_carries_its_status_and_code() {
    let error: ProviderError = GraphError::status(
        404,
        r#"{"error":{"code":"ErrorItemNotFound","message":"x"}}"#,
    )
    .into();
    let cause = error.cause().expect("a cause");
    assert_eq!(cause.status(), CauseStatus::Http(404));
    assert_eq!(
        cause.code().map(CauseCode::as_str),
        Some("ErrorItemNotFound")
    );
    assert_eq!(cause.to_string(), "HTTP 404 ErrorItemNotFound");
}

#[test]
fn a_body_without_a_code_leaves_the_status() {
    let error: ProviderError = GraphError::status(502, "<html>bad gateway</html>").into();
    assert_eq!(
        error.cause().map(ToString::to_string).as_deref(),
        Some("HTTP 502")
    );
}

#[test]
fn a_throttle_and_an_unconvertible_source_carry_theirs_too() {
    let throttled: ProviderError =
        GraphError::status(429, r#"{"error":{"code":"ApplicationThrottled"}}"#).into();
    assert_eq!(
        throttled.cause().map(ToString::to_string).as_deref(),
        Some("HTTP 429 ApplicationThrottled")
    );
    let unavailable: ProviderError = GraphError::status(
        500,
        r#"{"error":{"code":"ErrorMimeContentConversionFailed"}}"#,
    )
    .into();
    assert!(unavailable.is_unconvertible_source());
    assert_eq!(
        unavailable.cause().map(ToString::to_string).as_deref(),
        Some("HTTP 500 ErrorMimeContentConversionFailed")
    );
}

#[test]
fn a_failure_with_no_answer_has_no_cause() {
    assert!(
        ProviderError::from(GraphError::protocol("no id"))
            .cause()
            .is_none()
    );
}

#[test]
fn no_text_a_host_can_read_holds_what_the_server_wrote() {
    for status in [400, 401, 403, 404, 409, 410, 429, 500] {
        let error: ProviderError = GraphError::status(status, HOSTILE).into();
        let all = texts(&error);
        for leak in ["SECRET-MESSAGE", "bob", "Payroll", "example.com"] {
            assert!(!all.contains(leak), "{status}: {leak} in {all}");
        }
        // A code that is prose is no code.
        assert_eq!(error.cause().and_then(|c| c.code()), None);
    }
}

#[test]
fn a_typed_json_error_does_not_echo_the_value_it_refused() {
    let refused = serde_json::from_value::<u32>(serde_json::json!("SECRET-bob@example.com"))
        .expect_err("a string is no number");
    let error: ProviderError = GraphError::from(refused).into();
    let all = texts(&error);
    for leak in ["SECRET", "bob", "example.com"] {
        assert!(!all.contains(leak), "{leak} in {all}");
    }
    assert!(error.cause().is_none());
}
