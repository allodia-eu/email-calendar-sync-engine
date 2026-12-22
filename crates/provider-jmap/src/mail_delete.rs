//! Deleting a message for good, decided from the mailboxes the server has it in when the delete
//! runs: the local copy may be behind, and a delete can wait in the outbox for days.
//!
//! A JMAP message is one object filed in several mailboxes, and a `destroy` takes it from all of
//! them. So a message in Trash and in another mailbox leaves Trash alone, and one in Trash alone is
//! destroyed. One that is in other mailboxes only has been taken out of Trash since the delete was
//! asked for: nothing is done to it. An account without a Trash has nowhere to delete from, and
//! there a delete destroys, whatever the message is filed in.
//!
//! Each other write names the state of the read it was decided on (`ifInState`), so a mailbox added
//! in between has the server refuse it, and the mailboxes are read again.

use engine_core::{
    ids::{MailboxId, ProviderKey},
    mail::MailboxRole,
};
use serde_json::{Value, json};

use crate::{
    error::JmapError,
    executor::{Executor, write},
    mail::mailbox_from_json,
    mutate::{check_set_result_for, mailbox_pointer, update_args},
    request::{Request, capability},
    sync_ops::objects,
};

/// How often the mailboxes are read before the delete gives way to whatever keeps changing the
/// account.
const ATTEMPTS: usize = 5;

/// What the server says of a message a delete names.
struct Place {
    /// The state of the account's messages at the read.
    state: String,
    trash: Option<MailboxId>,
    /// Whether the message is in `trash`, and whether it is in any other mailbox.
    in_trash: bool,
    elsewhere: bool,
}

/// Deletes `target`; one that is gone already is deleted.
///
/// # Errors
///
/// [`JmapError::NotInTrash`] if the account has a Trash and the message is not in it,
/// [`JmapError::Overtaken`] if the account changed between every read and its write, or the
/// read's or the write's own error.
pub(crate) async fn delete(
    executor: &dyn Executor,
    mail_account: &str,
    target: &ProviderKey,
) -> Result<(), JmapError> {
    let target = target.as_str();
    for _ in 0..ATTEMPTS {
        let Some(place) = place_of(executor, mail_account, target).await? else {
            return Ok(());
        };
        let destroy = json!({ "accountId": mail_account, "destroy": [target] });
        let (mut arguments, applied, failed) = match &place.trash {
            Some(_) if !place.in_trash => return Err(JmapError::NotInTrash(target.to_owned())),
            Some(trash) if place.elsewhere => {
                let patch = json!({ mailbox_pointer(trash.as_str()): null });
                let update = update_args(mail_account, target, patch);
                (update, "updated", "notUpdated")
            }
            _ => (destroy, "destroyed", "notDestroyed"),
        };
        if place.trash.is_some() {
            arguments["ifInState"] = Value::String(place.state);
        }
        let mut request = Request::new([capability::CORE, capability::MAIL]);
        let call = request.invoke("Email/set", arguments);
        let result = match write(executor, &request, &call).await {
            Err(JmapError::Method { error_type, .. }) if error_type == "stateMismatch" => continue,
            answered => answered?,
        };
        return match check_set_result_for(&result, target, applied, failed) {
            Err(JmapError::Set { ref error_type, .. }) if error_type == "notFound" => Ok(()),
            other => other,
        };
    }
    Err(JmapError::Overtaken(target.to_owned()))
}

/// Where the server has `target`, or `None` if it has no such message.
async fn place_of(
    executor: &dyn Executor,
    mail_account: &str,
    target: &str,
) -> Result<Option<Place>, JmapError> {
    let mut request = Request::new([capability::CORE, capability::MAIL]);
    let mailboxes = request.invoke("Mailbox/get", json!({ "accountId": mail_account }));
    let message = json!({
        "accountId": mail_account,
        "ids": [target],
        "properties": ["mailboxIds"],
    });
    let message = request.invoke("Email/get", message);
    let response = executor.execute(&request).await?;
    let trash = objects(response.result(&mailboxes)?, mailbox_from_json)?
        .into_iter()
        .find(|mailbox| mailbox.role == Some(MailboxRole::Trash))
        .map(|mailbox| mailbox.id);

    let result = response.result(&message)?;
    let malformed = |what: &str| JmapError::protocol(format!("Email/get reply without {what}"));
    let state = result["state"]
        .as_str()
        .ok_or_else(|| malformed("a state"))?;
    let list = result["list"]
        .as_array()
        .ok_or_else(|| malformed("a list"))?;
    let Some(message) = list.iter().find(|message| message["id"] == target) else {
        return Ok(None);
    };
    let ids = message["mailboxIds"]
        .as_object()
        .ok_or_else(|| malformed("mailboxIds"))?;
    let is_trash = |id: &str| trash.as_ref().is_some_and(|trash| trash.as_str() == id);
    Ok(Some(Place {
        state: state.to_owned(),
        in_trash: ids.keys().any(|id| is_trash(id)),
        elsewhere: ids.keys().any(|id| !is_trash(id)),
        trash,
    }))
}
