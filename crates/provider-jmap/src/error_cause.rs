//! What a JMAP refusal says that can be shown: its status, its error type and the one property
//! or limit it names.
//!
//! A refusal's words (a `SetError`'s `description`, a problem document's `detail`) can echo what
//! the request carried, so none is kept in anything a host reads. The `type` of a method or set
//! error, a problem document's `type` and its `limit`, and the properties a `SetError` names, are
//! protocol tokens; each is kept only where it has the shape of a code ([`CauseCode`]), else it
//! reads as `unknown` or `other`. Its own file for the 500-line limit, beside `error.rs`.

use engine_provider::{CauseCode, FailureCause, ProviderError};
use serde_json::Value;

use crate::{error::JmapError, request::CallId};

/// The prefix of the problem types RFC 8620 §3.6.1 defines.
const PROBLEM_PREFIX: &str = "urn:ietf:params:jmap:error:";

/// `text` where it is a code's shape, else `unknown`: the form of an error type shown or kept.
pub(crate) fn token_or_unknown(text: &str) -> &str {
    if CauseCode::new(text).is_some() {
        text
    } else {
        "unknown"
    }
}

/// The property a `SetError` names, as shown and kept: the property itself where it is a code's
/// shape, else `other`. A pointer into one (`keywords/Payroll`, `locations/l1/name`) is cut to
/// the property (`keywords`, `locations`), since what follows is a key the account chose (a
/// keyword, an id). It stays a name, so a refusal that names it is still told apart from one
/// that names `uid` alone.
pub(crate) fn property_or_other(text: &str) -> String {
    let property = text.split_once('/').map_or(text, |(property, _)| property);
    CauseCode::new(property).map_or_else(
        || CauseCode::OTHER.to_owned(),
        |code| code.as_str().to_owned(),
    )
}

impl JmapError {
    /// A [`Method`](Self::Method) error for the call `call_id`, whose `type` the server gave.
    pub(crate) fn method(call_id: CallId, error_type: &str) -> Self {
        Self::Method {
            call_id,
            error_type: token_or_unknown(error_type).to_owned(),
        }
    }

    /// What the server answered, as a status and an error type and nothing it wrote in prose;
    /// `None` where no answer is behind the error. The one reading of a JMAP refusal for a host.
    ///
    /// A method or set error rides a `200`, so that is its status.
    #[must_use]
    pub fn cause(&self) -> Option<FailureCause> {
        let answered = FailureCause::http(200);
        match self {
            Self::Status { status, body, .. } => {
                let cause = FailureCause::http(*status);
                let Some(kind) = body.problem_type() else {
                    return Some(cause);
                };
                let cause = cause.with_code(kind.strip_prefix(PROBLEM_PREFIX).unwrap_or(kind));
                Some(match limit_named(body.as_str()) {
                    Some(limit) => cause.with_qualifier(&limit),
                    None => cause,
                })
            }
            Self::Method { error_type, .. } => Some(answered.with_code(error_type)),
            Self::Set {
                error_type,
                properties,
                ..
            } => {
                let cause = answered.with_code(error_type);
                Some(match properties.as_slice() {
                    [only] => cause.with_qualifier(only),
                    _ => cause,
                })
            }
            Self::UidHeld(_) => Some(
                answered
                    .with_code("invalidProperties")
                    .with_qualifier("uid"),
            ),
            Self::Unconfirmed(inner) => inner.cause(),
            Self::Credential(source) => source.cause().cloned(),
            _ => None,
        }
    }

    /// `error` with this error as its source and what the server answered as its cause: the one
    /// way an adapter turns a JMAP error into the engine's.
    pub(crate) fn carrying(self, error: ProviderError) -> ProviderError {
        error.with_cause(self.cause()).with_source(self)
    }
}

/// What a `SetError` the server answered for an object says: its type and the one property it
/// names. For an adapter that turns a refusal into an error of its own words.
pub(crate) fn set_error_cause(refusal: &Value) -> Option<FailureCause> {
    JmapError::refused("", refusal).cause()
}

/// The `limit` a problem document names (RFC 8620 §3.6.1), where it is a token.
fn limit_named(body: &str) -> Option<String> {
    let problem: Value = serde_json::from_str(body).ok()?;
    let limit = problem.get("limit")?.as_str()?;
    CauseCode::new(limit).map(|limit| limit.as_str().to_owned())
}

/// The `SetError` a `/set` result reports for `target` under `map` (`notCreated`,
/// `notUpdated` or `notDestroyed`), if any (RFC 8620 §5.3).
pub(crate) fn set_refusal<'a>(result: &'a Value, map: &str, target: &str) -> Option<&'a Value> {
    result.get(map).and_then(|refused| refused.get(target))
}

/// A `SetError`'s `type`, or `unknown` when it carries none.
pub(crate) fn set_error_type(set_error: &Value) -> &str {
    set_error
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
}

/// The ` (properties: a, b)` suffix a [`JmapError::Set`] message carries when it names any.
pub(crate) fn named_properties(properties: &[String]) -> String {
    if properties.is_empty() {
        String::new()
    } else {
        format!(" (properties: {})", properties.join(", "))
    }
}
