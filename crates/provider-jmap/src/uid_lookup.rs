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
/// otherwise the refusal as the server gave it. A lookup that fails leaves the refusal as it was.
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
    if refused.names_only_uid() && holds(executor, using, type_name, account, filter).await {
        return JmapError::UidHeld(object_id.to_owned());
    }
    refused
}

async fn holds(
    executor: &dyn Executor,
    using: &[&str],
    type_name: &str,
    account: &str,
    filter: Value,
) -> bool {
    let mut request = Request::new(using.iter().copied());
    let call = request.invoke(
        format!("{type_name}/query"),
        json!({ "accountId": account, "filter": filter, "limit": 1 }),
    );
    let Ok(response) = executor.execute(&request).await else {
        return false;
    };
    response
        .result(&call)
        .ok()
        .and_then(|result| result.get("ids"))
        .and_then(Value::as_array)
        .is_some_and(|ids| !ids.is_empty())
}
