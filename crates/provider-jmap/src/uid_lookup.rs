//! Telling a held `uid` from one the server refuses for its form.
//!
//! A create refused `invalidProperties` naming only `uid` is, on Stalwart, the answer to a `uid`
//! the account already holds (RFC 9610 §3), which is what a create retried after a lost answer
//! meets. A malformed or over-long `uid` draws the same answer, and calling that a conflict would
//! send a host to read back a copy that does not exist. So the refusal is a conflict only once
//! one lookup by `uid`, in the account and scope of the create, has found a copy.

use serde_json::{Value, json};

use crate::{error::JmapError, executor::Executor, request::Request};

/// The error for a create's `SetError`: [`JmapError::UidHeld`] where it names only `uid` and
/// `filter` (a `uid` filter, with the scope of the create) finds an object of `type_name`;
/// otherwise the refusal as the server gave it. A lookup the server refuses for its filter
/// (`unsupportedFilter`, `invalidArguments`) leaves the refusal as it was; any other failure of
/// it (a throttle, a refused credential, a lost connection) is returned as its own error, so
/// its class says what to do and is not hidden behind a `Permanent` one.
pub(crate) async fn create_refusal(
    executor: &dyn Executor,
    using: &[&str],
    type_name: &str,
    account: &str,
    filter: Value,
    object_id: &str,
    set_error: &Value,
) -> JmapError {
    let refused = JmapError::refused(object_id, set_error);
    if !refused.names_only_uid() {
        return refused;
    }
    match holds(executor, using, type_name, account, filter).await {
        Ok(true) => JmapError::UidHeld(object_id.to_owned()),
        Ok(false) => refused,
        Err(JmapError::Method { error_type, .. })
            if matches!(
                error_type.as_str(),
                "unsupportedFilter" | "invalidArguments"
            ) =>
        {
            refused
        }
        Err(lookup) => lookup,
    }
}

async fn holds(
    executor: &dyn Executor,
    using: &[&str],
    type_name: &str,
    account: &str,
    filter: Value,
) -> Result<bool, JmapError> {
    let mut request = Request::new(using.iter().copied());
    let call = request.invoke(
        format!("{type_name}/query"),
        json!({ "accountId": account, "filter": filter, "limit": 1 }),
    );
    let response = executor.execute(&request).await?;
    Ok(response
        .result(&call)?
        .get("ids")
        .and_then(Value::as_array)
        .is_some_and(|ids| !ids.is_empty()))
}
