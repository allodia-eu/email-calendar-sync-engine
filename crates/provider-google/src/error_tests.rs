//! Offline tests for [`GoogleError`]: its classes, and what it carries beside them.

use super::*;

const UNAUTHORIZED: &str = include_str!("../tests/fixtures/error/unauthorized.json");
const RATE_LIMIT: &str = include_str!("../tests/fixtures/error/rate_limit.json");
const FORBIDDEN: &str = include_str!("../tests/fixtures/error/forbidden.json");
const HISTORY_GONE: &str = include_str!("../tests/fixtures/error/history_gone.json");
const SYNC_TOKEN_GONE: &str = include_str!("../tests/fixtures/error/sync_token_gone.json");
const INVALID_LABEL: &str = include_str!("../tests/fixtures/error/invalid_label.json");
const CONTACTS_SYNC_TOKEN_EXPIRED: &str =
    include_str!("../tests/fixtures/error/contacts_sync_token_expired.json");
const CONTACTS_STALE_ETAG: &str = include_str!("../tests/fixtures/error/contacts_stale_etag.json");

#[test]
fn real_error_bodies_yield_their_reason_and_class() {
    let unauth = GoogleError::status(401, UNAUTHORIZED);
    assert!(matches!(&unauth, GoogleError::Status { reason: Some(r), .. } if r == "authError"));
    assert_eq!(unauth.failure_class(), FailureClass::Authentication);
    // Display carries the status, reason, and body.
    assert!(unauth.to_string().contains("401"));
    assert!(unauth.to_string().contains("authError"));
}

#[test]
fn a_403_is_a_rate_limit_only_when_its_reason_says_so() {
    // A 403 whose reason is a rate/quota limit throttles (retry with backoff)…
    let limited = GoogleError::status(403, RATE_LIMIT);
    assert!(
        matches!(&limited, GoogleError::Status { reason: Some(r), .. } if r == "rateLimitExceeded")
    );
    assert_eq!(limited.failure_class(), FailureClass::RateLimited);
    // …while a 403 for insufficient scopes is permanent (never retried).
    let forbidden = GoogleError::status(403, FORBIDDEN);
    assert_eq!(forbidden.failure_class(), FailureClass::Permanent);
}

#[test]
fn an_unknown_label_is_a_permanent_400_not_a_conflict() {
    // Captured live: `messages.modify` with `addLabelIds:["ALL_MAIL"]` — the synthetic
    // id this adapter reserves for its archive mailbox — comes back
    // `400 invalidArgument: Invalid label: ALL_MAIL`. That is what archiving used to
    // send, and it is why `mutate::move_to` now adds no label for that destination.
    //
    // It must classify **Permanent**: no retry fixes a label Gmail does not have, and
    // the 400 `FAILED_PRECONDITION` → `Conflict` arm (People's stale-etag write) must
    // not swallow it into a refetch-and-retry loop.
    let invalid = GoogleError::status(400, INVALID_LABEL);
    assert!(
        matches!(&invalid, GoogleError::Status { reason: Some(r), .. } if r == "invalidArgument")
    );
    assert_eq!(invalid.failure_class(), FailureClass::Permanent);
}

#[test]
fn calendar_410_needs_resync_but_gmail_404_stays_permanent() {
    // Calendar's expired syncToken → 410 → a full resync.
    let sync_gone = GoogleError::status(410, SYNC_TOKEN_GONE);
    assert_eq!(sync_gone.failure_class(), FailureClass::NeedsResync);
    // Gmail's aged-out historyId → 404, which is *not* globally a resync (a 404 on
    // a message get just means gone); the fetch layer special-cases the history call
    // and converts it into the explicit HistoryExpired signal.
    let history_gone = GoogleError::status(404, HISTORY_GONE);
    assert_eq!(history_gone.failure_class(), FailureClass::Permanent);
    let expired = GoogleError::history_expired("startHistoryId too old");
    assert_eq!(expired.failure_class(), FailureClass::NeedsResync);
    assert!(expired.to_string().contains("full resync"));
}

#[test]
fn people_expired_sync_token_needs_resync_but_a_stale_etag_stays_a_conflict() {
    // Captured from a client that last synced contacts more than seven days earlier:
    // the status and code are a stale-etag write's, and only the `ErrorInfo` differs.
    let expired = GoogleError::status(400, CONTACTS_SYNC_TOKEN_EXPIRED);
    assert_eq!(expired.failure_class(), FailureClass::NeedsResync);
    let stale = GoogleError::status(400, CONTACTS_STALE_ETAG);
    assert_eq!(stale.failure_class(), FailureClass::Conflict);
}

#[test]
fn status_codes_map_to_engine_classes() {
    assert_eq!(
        GoogleError::status(429, "{}").failure_class(),
        FailureClass::RateLimited
    );
    assert_eq!(
        GoogleError::status(503, "{}").failure_class(),
        FailureClass::Retryable
    );
    assert_eq!(
        GoogleError::status(412, "{}").failure_class(),
        FailureClass::Conflict
    );
    assert_eq!(
        GoogleError::status(409, "{}").failure_class(),
        FailureClass::Conflict
    );
    assert_eq!(
        GoogleError::status(400, "{}").failure_class(),
        FailureClass::Permanent
    );
}

#[test]
fn a_body_without_the_envelope_has_no_reason() {
    assert!(matches!(
        GoogleError::status(400, "not json at all"),
        GoogleError::Status { reason: None, .. }
    ));
    assert!(matches!(
        GoogleError::status(500, r#"{"unexpected":true}"#),
        GoogleError::Status { reason: None, .. }
    ));
}

#[test]
fn protocol_and_json_errors_are_permanent() {
    let protocol = GoogleError::protocol("response had no messages array");
    assert_eq!(protocol.failure_class(), FailureClass::Permanent);
    assert!(protocol.to_string().contains("no messages array"));

    let json: GoogleError = serde_json::from_str::<Value>("{ not json")
        .unwrap_err()
        .into();
    assert_eq!(json.failure_class(), FailureClass::Permanent);
    assert!(json.to_string().contains("malformed Google JSON"));
}

#[test]
fn converts_into_classified_provider_error_with_source() {
    let provider: ProviderError = GoogleError::status(401, UNAUTHORIZED).into();
    assert_eq!(provider.class(), FailureClass::Authentication);
    assert!(std::error::Error::source(&provider).is_some());
}
