//! What a JMAP refusal tells a host: its status and code, and none of its words.

use core::fmt::Write as _;

use engine_provider::{CauseCode, ProviderError};
use serde_json::json;

use super::*;
use crate::request::CallId;

const HOSTILE: &str = "Payroll for bob@example.com";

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

fn said(error: impl Into<ProviderError>) -> Option<String> {
    error.into().cause().map(ToString::to_string)
}

fn call() -> CallId {
    CallId::from_wire("c0")
}

#[test]
fn a_problem_details_refusal_carries_its_status_type_and_limit() {
    let body =
        r#"{"type":"urn:ietf:params:jmap:error:limit","limit":"maxSizeRequest","detail":"x"}"#;
    assert_eq!(
        said(JmapError::status(400, body)).as_deref(),
        Some("HTTP 400 limit maxSizeRequest")
    );
    let unknown = r#"{"type":"urn:ietf:params:jmap:error:unknownCapability"}"#;
    assert_eq!(
        said(JmapError::status(400, unknown)).as_deref(),
        Some("HTTP 400 unknownCapability")
    );
    assert_eq!(
        said(JmapError::status(503, "<html>down</html>")).as_deref(),
        Some("HTTP 503")
    );
}

#[test]
fn a_method_error_and_a_set_error_carry_their_type_and_the_one_property_they_name() {
    let method = JmapError::Method {
        call_id: call(),
        error_type: "overQuota".into(),
    };
    assert_eq!(said(method).as_deref(), Some("HTTP 200 overQuota"));
    let refusal = json!({"type": "invalidProperties", "properties": ["uid"], "description": "x"});
    assert_eq!(
        said(JmapError::refused("c1", &refusal)).as_deref(),
        Some("HTTP 200 invalidProperties uid")
    );
    let two = json!({"type": "invalidProperties", "properties": ["uid", "name"]});
    assert_eq!(
        said(JmapError::refused("c1", &two)).as_deref(),
        Some("HTTP 200 invalidProperties")
    );
    assert_eq!(
        said(JmapError::set("c1", "notFound")).as_deref(),
        Some("HTTP 200 notFound")
    );
}

#[test]
fn an_unconfirmed_write_says_what_the_server_answered() {
    let unconfirmed = JmapError::Method {
        call_id: call(),
        error_type: "serverPartialFail".into(),
    }
    .after_write();
    assert_eq!(
        said(unconfirmed).as_deref(),
        Some("HTTP 200 serverPartialFail")
    );
}

#[test]
fn a_failure_with_no_answer_has_no_cause() {
    assert!(
        ProviderError::from(JmapError::protocol("no id"))
            .cause()
            .is_none()
    );
}

#[test]
fn a_property_that_is_not_a_plain_name_cannot_pass_for_uid() {
    // `names_only_uid` reads the properties as sent: a refusal that also names a field with a
    // pointer in it is not one that names `uid` alone.
    let refusal = json!({"type": "invalidProperties", "properties": ["uid", "keywords/Payroll"]});
    let error = JmapError::refused("c1", &refusal);
    assert!(!error.names_only_uid());
}

#[test]
fn no_text_a_host_can_read_holds_what_the_server_wrote() {
    let hostile_refusal = json!({"type": HOSTILE, "properties": [HOSTILE, "keywords/SECRET"], "description": "SECRET"});
    let body = format!(r#"{{"type":"{HOSTILE}","title":"SECRET","detail":"SECRET bob"}}"#);
    let typed = serde_json::from_value::<u32>(json!("SECRET-bob@example.com")).unwrap_err();
    let errors = [
        JmapError::refused("c1", &hostile_refusal),
        JmapError::set("c1", HOSTILE),
        JmapError::method(call(), HOSTILE),
        JmapError::status(400, body.clone()),
        JmapError::status(429, body),
        typed.into(),
    ];
    for error in errors {
        let error: ProviderError = error.into();
        let all = texts(&error);
        for leak in ["SECRET", "bob", "Payroll", "example.com"] {
            assert!(!all.contains(leak), "{leak} in {all}");
        }
        assert_ne!(
            error.cause().and_then(|c| c.code()).map(CauseCode::as_str),
            Some(HOSTILE)
        );
    }
}

#[test]
fn a_problem_type_is_one_of_the_closed_set_or_other_and_never_the_servers_uri() {
    for hostile in [
        "urn:x:alice%40example.com",
        "https://x.test/e?user=alice%40example.com",
        "urn:ietf:params:jmap:error:alice",
    ] {
        let body = format!(r#"{{"type":"{hostile}"}}"#);
        let error = JmapError::status(400, body);
        assert_eq!(said(error).as_deref(), Some("HTTP 400 other"));
        let error =
            ProviderError::from(JmapError::status(400, format!(r#"{{"type":"{hostile}"}}"#)));
        let shown = texts(&error);
        assert!(
            !shown.contains("alice") && !shown.contains("x.test"),
            "{shown}"
        );
    }
    for known in ["unknownCapability", "notJSON", "notRequest", "limit"] {
        let body = format!(r#"{{"type":"urn:ietf:params:jmap:error:{known}"}}"#);
        assert_eq!(
            said(JmapError::status(400, body)),
            Some(format!("HTTP 400 {known}"))
        );
    }
}

#[test]
fn about_blank_names_no_type_and_only_the_top_level_type_counts() {
    assert_eq!(
        said(JmapError::status(
            401,
            r#"{"type":"about:blank","status":401}"#
        ))
        .as_deref(),
        Some("HTTP 401")
    );
    // A string value "type" earlier in the body does not hide the real type, and a nested
    // `type` does not win over the top-level one.
    let body = r#"{"detail":"\"type\":\"urn:ietf:params:jmap:error:notJSON\"","extra":{"type":"urn:ietf:params:jmap:error:notRequest"},"type":"urn:ietf:params:jmap:error:limit"}"#;
    assert_eq!(
        said(JmapError::status(400, body)).as_deref(),
        Some("HTTP 400 limit")
    );
    let nested = r#"{"extra":{"type":"urn:ietf:params:jmap:error:notRequest"}}"#;
    assert_eq!(
        said(JmapError::status(400, nested)).as_deref(),
        Some("HTTP 400")
    );
}

#[test]
fn a_type_that_is_no_token_reads_as_other_not_unknown() {
    let method = JmapError::method(call(), "has spaces");
    assert_eq!(said(method).as_deref(), Some("HTTP 200 other"));
    let set = JmapError::refused("c0", &json!({"type": "a b"}));
    assert_eq!(said(set).as_deref(), Some("HTTP 200 other"));
}
