//! Storing a draft on the server, and removing one: `Email/set` against the account's
//! Drafts mailbox.
//!
//! The object stored is exactly the one the send path creates before it submits
//! ([`build_draft`]), which is the whole difference between saving and sending on JMAP:
//! a draft is a submission that never got its `EmailSubmission/set`.
//!
//! **A replaced draft is destroyed only once its successor is stored**, by a request of its own.
//! One `Email/set` with both would be judged object by object (RFC 8620 §5.3): a server may refuse
//! the create, over quota say, and carry out the destroy beside it, which leaves the account
//! without the only copy of what somebody wrote. So the create goes first, the destroy follows only
//! an answer that names the new message, and a destroy that fails leaves two drafts, never none.
//!
//! **A draft's keywords are part of its create**, beside `$draft` and `$seen`. Every save
//! creates a new message, so each one carries exactly the keywords that save asked for.

use engine_core::{
    ids::ProviderKey,
    mail::{MailboxRole, MessageMetadata},
};
use engine_provider::{Draft, DraftReceipt};
use serde_json::{Map, Value, json};

use crate::{
    error::JmapError,
    executor::{Executor, write},
    mail::mailbox_from_json,
    mutate::check_set_result_for,
    request::{Request, capability},
    submit::{Created, build_draft, created, role_id},
    sync_ops::objects,
};

/// Stores `draft` in the account's Drafts mailbox carrying the keywords of `metadata`, then
/// destroys the message named by `replacing`, and returns the new message's id and the keywords it
/// carries: all of them, since a create the server accepted holds every keyword it was given.
///
/// # Errors
///
/// [`JmapError`] if the Drafts mailbox cannot be resolved, an attachment upload fails,
/// or the server refused the create; [`JmapError::Unconfirmed`] if the draft may have been stored
/// and no answer says so, and then nothing is destroyed. A `destroy` that failed is **not** an
/// error: the draft the caller asked for is stored either way, and failing here would have the
/// caller create a further copy on retry.
pub(crate) async fn put_draft(
    executor: &dyn Executor,
    mail_account: &str,
    draft: &Draft,
    replacing: Option<&ProviderKey>,
    metadata: &MessageMetadata,
) -> Result<DraftReceipt, JmapError> {
    let drafts = drafts_mailbox(executor, mail_account).await?;
    // Attachment bytes first: the draft references each by the server-assigned `blobId`,
    // which cannot be known before the upload (RFC 8620 §6.1). A re-save reuses the blob
    // the stored draft already carries wherever the attachment is unchanged, so saving
    // again does not re-send a file the server has (`crate::drafts_blobs`).
    let blob_ids = crate::drafts_blobs::resolve(executor, mail_account, draft, replacing).await?;

    let mut req = Request::new([capability::CORE, capability::MAIL]);
    let mut create = Map::new();
    let mut stored = build_draft(&drafts, draft, &blob_ids);
    for keyword in &metadata.keywords {
        stored["keywords"][keyword.as_str()] = Value::Bool(true);
    }
    create.insert("draft".to_owned(), stored);
    let set = req.invoke(
        "Email/set",
        json!({ "accountId": mail_account, "create": create }),
    );

    let resp = (executor.execute(&req).await).map_err(JmapError::after_write)?;
    let key = match created(&resp, &set, "draft") {
        Created::As(id) => ProviderKey::new(id)
            .map_err(|e| JmapError::protocol(format!("bad created email id: {e}")).after_write())?,
        Created::Refused(err) => return Err(err),
        Created::Unsaid(err) => return Err(err.after_write()),
    };
    if let Some(superseded) = replacing {
        // Best effort by design (see the module note).
        let _ = delete_draft(executor, mail_account, superseded).await;
    }
    // The server stamps a draft's arrival time itself, so only the keywords are kept.
    Ok(DraftReceipt::stored(key)
        .with_kept(MessageMetadata::default().with_keywords(metadata.keywords.clone())))
}

/// Destroys a stored draft, reporting one that is already gone as done.
///
/// # Errors
///
/// [`JmapError`] on a transport failure or a `SetError` other than `notFound`.
pub(crate) async fn delete_draft(
    executor: &dyn Executor,
    mail_account: &str,
    draft: &ProviderKey,
) -> Result<(), JmapError> {
    let mut req = Request::new([capability::CORE, capability::MAIL]);
    let set = req.invoke(
        "Email/set",
        json!({ "accountId": mail_account, "destroy": [draft.as_str()] }),
    );

    let result = write(executor, &req, &set).await?;
    settled(&result, draft)
}

/// Reads a `destroy`'s outcome, treating an absent message as the state asked for: `notFound`
/// names a message that is gone, which is what was asked.
fn settled(result: &Value, draft: &ProviderKey) -> Result<(), JmapError> {
    match check_set_result_for(result, draft.as_str(), "destroyed", "notDestroyed") {
        Err(JmapError::Set { ref error_type, .. }) if error_type == "notFound" => Ok(()),
        other => other,
    }
}

/// The id of the account's Drafts mailbox.
async fn drafts_mailbox(executor: &dyn Executor, mail_account: &str) -> Result<String, JmapError> {
    let mut req = Request::new([capability::CORE, capability::MAIL]);
    let mailboxes = req.invoke("Mailbox/get", json!({ "accountId": mail_account }));
    let resp = executor.execute(&req).await?;
    let list = objects(resp.result(&mailboxes)?, mailbox_from_json)?;
    role_id(&list, &MailboxRole::Drafts)
}

#[cfg(test)]
#[path = "drafts_tests.rs"]
mod tests;
