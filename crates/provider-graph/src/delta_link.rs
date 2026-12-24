//! Whether a stored cursor holds a delta link at all, and whether Graph refused the one it holds.
//!
//! Graph's cursors are its own `@odata.deltaLink` addresses. Where Graph ends a listing with none,
//! what is stored is a placeholder. A string that is no address never reaches Graph, so Graph
//! cannot answer that the cursor is gone, and the request fails the same way on every pass.

use engine_core::error::FailureClass;
use serde_json::Value;

use crate::error::GraphError;

/// `stored`, if it is an absolute web address; otherwise only a new snapshot can replace it.
pub(crate) fn delta_link(stored: &str) -> Option<&str> {
    let url = reqwest::Url::parse(stored).ok()?;
    matches!(url.scheme(), "https" | "http").then_some(stored)
}

/// Whether `error`, the answer to a stored delta link, refuses the link itself, so that only a new
/// snapshot can replace it.
///
/// The caller says what was asked for. Mail and calendars ask this of the stored link alone, and
/// contacts also of the later pages of its delta, until one has held a changed card.
pub(crate) fn is_refused(error: &GraphError) -> bool {
    error.failure_class() == FailureClass::NeedsResync || is_unreadable_token(error)
}

/// Whether Graph says it cannot read the token of the link (one cut short, or with a character
/// changed). It has no code of its own for that: `BadRequest` is also its answer to a call the
/// account does not support, so the message is part of the match. Graph says the same of a page
/// token, so the message does not say which of the two was refused.
fn is_unreadable_token(error: &GraphError) -> bool {
    let GraphError::Status {
        status: 400,
        code: Some(code),
        body,
        ..
    } = error
    else {
        return false;
    };
    code == "BadRequest"
        && serde_json::from_str::<Value>(body.as_str())
            .is_ok_and(|body| body["error"]["message"] == "Badly formed token.")
}

#[cfg(test)]
#[path = "delta_link_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "refused_page_tests.rs"]
mod refused_page_tests;

#[cfg(test)]
#[path = "unreadable_token_tests.rs"]
mod unreadable_token_tests;
