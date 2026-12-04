//! What a DAV refusal tells a host: its status and the precondition it names, and none of its
//! words.

use core::fmt::Write as _;

use engine_provider::{CauseCode, CauseStatus, FailureCause, ProviderError};

use super::*;

const STALWART_UID_HELD: &str =
    include_str!("../tests/fixtures/import/stalwart-put-second-uid.xml");
const NEXTCLOUD_UID_HELD: &str =
    include_str!("../tests/fixtures/import/nextcloud-put-second-uid.xml");
const HOSTILE: &str = r#"<D:error xmlns:D="DAV:"><D:SECRET-bob>SECRET-MESSAGE bob@example.com</D:SECRET-bob></D:error>"#;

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

fn code(error: &ProviderError) -> Option<String> {
    error
        .cause()?
        .code()
        .map(CauseCode::as_str)
        .map(str::to_owned)
}

#[test]
fn a_refusal_carries_its_status_and_the_precondition_it_names() {
    let held: ProviderError = CalDavError::status(403, STALWART_UID_HELD).into();
    assert_eq!(
        held.cause().map(ToString::to_string).as_deref(),
        Some("HTTP 403 no-uid-conflict")
    );
    // Nextcloud's SabreDAV adds its own exception and message elements beside the precondition.
    let held: ProviderError = CalDavError::status(409, NEXTCLOUD_UID_HELD).into();
    assert_eq!(
        held.cause().map(ToString::to_string).as_deref(),
        Some("HTTP 409 no-uid-conflict")
    );
    assert_eq!(
        held.cause().map(FailureCause::status),
        Some(CauseStatus::Http(409))
    );
}

#[test]
fn a_precondition_the_registry_does_not_list_is_other() {
    let error: ProviderError = CalDavError::status(403, HOSTILE).into();
    assert_eq!(code(&error).as_deref(), Some("other"));
}

#[test]
fn a_body_that_is_not_a_dav_error_has_no_code() {
    for body in [
        "",
        "<html>Forbidden</html>",
        "plain text",
        r#"<D:multistatus xmlns:D="DAV:"/>"#,
    ] {
        let error: ProviderError = CalDavError::status(403, body).into();
        assert_eq!(
            error.cause().map(ToString::to_string).as_deref(),
            Some("HTTP 403"),
            "{body}"
        );
    }
}

#[test]
fn a_concurrency_refusal_names_its_limit() {
    let body = r#"{"type":"urn:ietf:params:jmap:error:limit","limit":"maxConcurrentRequests"}"#;
    let error: ProviderError = CalDavError::status(400, body).into();
    assert_eq!(
        error.cause().map(ToString::to_string).as_deref(),
        Some("HTTP 400 limit maxConcurrentRequests")
    );
}

#[test]
fn a_write_refusal_and_a_content_free_error_carry_the_cause_too() {
    let object = CalDavError::status(412, r#"<D:error xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><C:valid-calendar-data/></D:error>"#)
        .refused_write("put");
    assert!(object.is_item_unavailable());
    assert_eq!(
        object.cause().map(ToString::to_string).as_deref(),
        Some("HTTP 412 valid-calendar-data")
    );
    let full = CalDavError::status(507, "").refused_write("put");
    assert_eq!(
        full.cause().map(ToString::to_string).as_deref(),
        Some("HTTP 507")
    );
    let plain = CalDavError::status(503, "").content_free("list");
    assert_eq!(
        plain.cause().map(ToString::to_string).as_deref(),
        Some("HTTP 503")
    );
    let stored = CalDavError::NotStored(204).content_free("create");
    assert_eq!(
        stored.cause().map(ToString::to_string).as_deref(),
        Some("HTTP 204")
    );
}

#[test]
fn a_failure_with_no_answer_has_no_cause() {
    assert!(
        ProviderError::from(CalDavError::protocol("no href"))
            .cause()
            .is_none()
    );
}

#[test]
fn no_text_a_host_can_read_holds_what_the_server_wrote() {
    for status in [400, 401, 403, 404, 409, 412, 423, 429, 500, 507] {
        for error in [
            ProviderError::from(CalDavError::status(status, HOSTILE)),
            CalDavError::status(status, HOSTILE).content_free("list"),
            CalDavError::status(status, HOSTILE).refused_write("put"),
            CalDavError::status(status, HOSTILE).into_write_error("put"),
        ] {
            let all = texts(&error);
            for leak in ["SECRET", "bob", "example.com"] {
                assert!(!all.contains(leak), "{status}: {leak} in {all}");
            }
        }
    }
}
