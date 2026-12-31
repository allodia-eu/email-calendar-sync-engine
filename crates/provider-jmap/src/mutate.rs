//! Applying a [`MailEdit`] to an already-synced message via `Email/set`
//! (RFC 8621 §4.6).
//!
//! JMAP folds the provider-neutral mail edits (`modeling.md`) onto **one** `Email/set` call:
//!
//! - [`MailEdit::SetKeywords`] → a `keywords/<kw>` [PatchObject](https://www.rfc-editor.org/rfc/rfc8620#section-5.3)
//!   (`true` to set a keyword, `null` to clear it) — mark read/unread (`$seen`), flag/unflag
//!   (`$flagged`), or any user keyword.
//! - [`MailEdit::SetMailboxes`] → `mailboxIds/<id>` patches (`true` to file the message in a
//!   mailbox, `null` to take it out), leaving its other mailboxes.
//! - [`MailEdit::SetCategories`] is refused before sending: JMAP has no categories, its labels are
//!   keywords.
//! - [`MailEdit::MoveTo`] with a source → `mailboxIds/<id>` patches: into the destination and out
//!   of the source, leaving its other mailboxes. Without one, a `mailboxIds` **replacement**, so
//!   the message ends up in exactly the destination.
//! - [`MailEdit::Delete`] → out of Trash, or a `destroy`, as the server has it filed
//!   (`mail_delete`).
//!
//! A JMAP object id is account-global and **stable across a move**, so the receipt's
//! key is the (unchanged) target id and the next sync reconciles the new membership —
//! unlike IMAP, where a move synthesizes a new `(mailbox, UIDVALIDITY, UID)` key. A
//! per-object `SetError` (RFC 8620 §5.3) maps into the engine failure taxonomy through
//! [`JmapError::Set`]: a `notFound`/`stateMismatch` is a [`Conflict`] (re-sync, then
//! retry), matching the IMAP stale-UID contract.
//!
//! [`Conflict`]: engine_core::error::FailureClass::Conflict

use engine_core::sync::SyncState;
use engine_provider::{MailEdit, MailEditReceipt};
use serde_json::{Map, Value, json};

use crate::{
    error::{JmapError, set_refusal},
    executor::{Executor, write},
    request::{Request, capability},
};

/// Applies `edit` to its target message under `mail_account` via `Email/set`,
/// returning a receipt carrying the (unchanged) target key.
///
/// # Errors
///
/// As [`edit_mail_guarded`], without a guard to be refused by.
pub(crate) async fn edit_mail(
    executor: &dyn Executor,
    mail_account: &str,
    edit: &MailEdit,
) -> Result<MailEditReceipt, JmapError> {
    let (receipt, _) = edit_mail_guarded(executor, mail_account, edit, None).await?;
    Ok(receipt)
}

/// [`edit_mail`], applied only while the account's mail is in the state `guard` names
/// (`ifInState`, RFC 8620 §5.3). Also returns the state the edit left it in, where the server
/// named one.
///
/// # Errors
///
/// Returns [`JmapError`] on a transport/method failure (a `stateMismatch` among them when the
/// mail had left `guard`), [`JmapError::Set`] when the server rejects the object with a
/// `SetError`, or [`JmapError::Unconfirmed`] when the edit may have been made and no answer says
/// so.
pub(crate) async fn edit_mail_guarded(
    executor: &dyn Executor,
    mail_account: &str,
    edit: &MailEdit,
    guard: Option<&SyncState>,
) -> Result<(MailEditReceipt, Option<SyncState>), JmapError> {
    let target = edit.target();
    let new_state = if let Some(patch) = patch(edit)? {
        let mut req = Request::new([capability::CORE, capability::MAIL]);
        let mut arguments = update_args(mail_account, target.as_str(), patch);
        if let Some(guard) = guard {
            arguments["ifInState"] = json!(guard.as_str());
        }
        let call = req.invoke("Email/set", arguments);
        let result = write(executor, &req, &call).await?;
        check_set_result_for(&result, target.as_str(), "updated", "notUpdated")?;
        new_state(&result)
    } else {
        crate::mail_delete::delete(executor, mail_account, target, guard).await?
    };
    // `id` is "immutable; server-set" (RFC 8621 §4.1.1), so a move leaves it.
    let moved_key = matches!(edit, MailEdit::MoveTo { .. }).then(|| target.clone());
    let receipt = MailEditReceipt::new(target.clone()).with_moved_key(moved_key);
    Ok((receipt, new_state))
}

/// The state a write's answer says it left its type in (`newState`, RFC 8620 §5.3).
pub(crate) fn new_state(result: &Value) -> Option<SyncState> {
    let state = result.get("newState").and_then(Value::as_str)?;
    Some(SyncState::new(state))
}

/// The PatchObject `edit` makes of its message; none for a delete, which only the server's
/// mailboxes decide.
fn patch(edit: &MailEdit) -> Result<Option<Value>, JmapError> {
    let mut patch = Map::new();
    match edit {
        MailEdit::SetKeywords { add, remove, .. } => {
            for keyword in add {
                patch.insert(keyword_pointer(keyword.as_str()), Value::Bool(true));
            }
            for keyword in remove {
                patch.insert(keyword_pointer(keyword.as_str()), Value::Null);
            }
        }
        MailEdit::SetMailboxes { add, remove, .. } => {
            for mailbox in add {
                patch.insert(mailbox_pointer(mailbox.as_str()), Value::Bool(true));
            }
            for mailbox in remove {
                patch.insert(mailbox_pointer(mailbox.as_str()), Value::Null);
            }
        }
        MailEdit::SetCategories { .. } => {
            return Err(JmapError::Refused(
                "JMAP has no categories; its labels are keywords".to_owned(),
            ));
        }
        MailEdit::MoveTo {
            destination,
            source: Some(source),
            ..
        } => {
            patch.insert(mailbox_pointer(source.as_str()), Value::Null);
            // Last, so that a move within one mailbox leaves the message there.
            patch.insert(mailbox_pointer(destination.as_str()), Value::Bool(true));
        }
        MailEdit::MoveTo {
            destination,
            source: None,
            ..
        } => {
            // Whatever the message is filed in, it ends up in exactly the destination.
            let mailbox_ids = json!({ destination.as_str(): true });
            patch.insert("mailboxIds".to_owned(), mailbox_ids);
        }
        MailEdit::Delete { .. } => return Ok(None),
    }
    Ok(Some(Value::Object(patch)))
}

/// Wraps a per-object patch in `{ accountId, update: { <target>: <patch> } }`.
pub(crate) fn update_args(mail_account: &str, target: &str, patch: Value) -> Value {
    let mut update = Map::new();
    update.insert(target.to_owned(), patch);
    json!({ "accountId": mail_account, "update": update })
}

/// The PatchObject key for a keyword, JSON-Pointer-escaped (RFC 6901 §3): `~` → `~0`,
/// `/` → `~1`. JMAP keywords may contain both (RFC 8621 §4.1.1 permits every printable
/// ASCII bar a short blocklist), so an unescaped `keywords/<kw>` pointer would be
/// ambiguous.
pub(crate) fn keyword_pointer(keyword: &str) -> String {
    format!("keywords/{}", keyword.replace('~', "~0").replace('/', "~1"))
}

/// The PatchObject key for membership of a mailbox, escaped as [`keyword_pointer`] escapes a
/// keyword (a JMAP id is `[A-Za-z0-9_-]`, so the escape changes nothing a conforming server sends).
pub(crate) fn mailbox_pointer(mailbox: &str) -> String {
    format!(
        "mailboxIds/{}",
        mailbox.replace('~', "~0").replace('/', "~1")
    )
}

/// The acknowledgement rule shared by every `Email/set` this adapter sends: a
/// `SetError` under `failed` is a classified [`JmapError::Set`], and a target named in neither map
/// may have been changed or not ([`JmapError::unanswered`]), never a false success.
pub(crate) fn check_set_result_for(
    result: &Value,
    target: &str,
    applied: &str,
    failed: &str,
) -> Result<(), JmapError> {
    let destroy = applied == "destroyed";

    if let Some(refusal) = set_refusal(result, failed, target) {
        return Err(JmapError::refused(target, refusal));
    }

    // `destroyed` is an array of ids; `updated` is an object keyed by id (its value may
    // be `null` when the server made no extra server-set changes — still an ack).
    let acknowledged = if destroy {
        result
            .get(applied)
            .and_then(Value::as_array)
            .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(target)))
    } else {
        result.get(applied).and_then(|u| u.get(target)).is_some()
    };

    if acknowledged {
        Ok(())
    } else {
        Err(JmapError::unanswered(target, applied, failed))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use engine_core::{
        error::FailureClass,
        ids::{MailboxId, ProviderKey},
        mail::{Keyword, SystemKeyword},
    };

    use super::*;

    fn target() -> ProviderKey {
        ProviderKey::new("eaaaaab").unwrap()
    }

    fn keywords(add: &[Keyword], remove: &[Keyword]) -> MailEdit {
        MailEdit::SetKeywords {
            target: target(),
            add: add.iter().cloned().collect::<BTreeSet<_>>(),
            remove: remove.iter().cloned().collect::<BTreeSet<_>>(),
        }
    }

    #[test]
    fn set_keywords_builds_a_patch_of_true_and_null() {
        let edit = keywords(
            &[Keyword::system(SystemKeyword::Seen)],
            &[Keyword::system(SystemKeyword::Flagged)],
        );
        let patch = patch(&edit).unwrap().unwrap();
        // Add → `true`, remove → `null`.
        assert_eq!(patch["keywords/$seen"], json!(true));
        assert_eq!(patch["keywords/$flagged"], Value::Null);
    }

    #[test]
    fn keyword_pointer_is_json_pointer_escaped() {
        // A keyword may contain `/` and `~`; both must be escaped in the pointer so the
        // server does not read them as pointer separators.
        let edit = keywords(&[Keyword::new("a/b~c").unwrap()], &[]);
        let patch = patch(&edit).unwrap().unwrap();
        assert!(patch.get("keywords/a~1b~0c").is_some());
    }

    #[test]
    fn a_move_from_nowhere_replaces_the_whole_mailbox_membership() {
        let edit = MailEdit::move_to(target(), MailboxId::try_from("dest").unwrap());
        let replacement = json!({ "mailboxIds": { "dest": true } });
        assert_eq!(patch(&edit).unwrap(), Some(replacement));
    }

    #[test]
    fn a_mailbox_change_patches_only_the_mailboxes_it_names() {
        let edit = MailEdit::SetMailboxes {
            target: target(),
            add: [MailboxId::try_from("m-in").unwrap()].into_iter().collect(),
            remove: [MailboxId::try_from("m-out").unwrap()]
                .into_iter()
                .collect(),
        };
        let changed = json!({ "mailboxIds/m-in": true, "mailboxIds/m-out": null });
        assert_eq!(patch(&edit).unwrap(), Some(changed));
    }

    #[test]
    fn categories_are_refused_before_sending() {
        let edit = MailEdit::SetCategories {
            target: target(),
            add: [engine_core::mail::Category::new("Blue").unwrap()]
                .into_iter()
                .collect(),
            remove: BTreeSet::new(),
        };
        let err = patch(&edit).unwrap_err();
        assert!(!err.failure_class().is_retryable());
    }

    /// What an answer to a change of `eaaaaab` says of it, and to a destroy.
    fn updated(result: &Value) -> Result<(), JmapError> {
        check_set_result_for(result, "eaaaaab", "updated", "notUpdated")
    }

    fn destroyed(result: &Value) -> Result<(), JmapError> {
        check_set_result_for(result, "eaaaaab", "destroyed", "notDestroyed")
    }

    #[test]
    fn updated_ack_is_success_even_when_null() {
        // The server returns the id under `updated` with a `null` value (no extra
        // server-set changes) — still an acknowledgement.
        let result = json!({ "updated": { "eaaaaab": null } });
        assert!(updated(&result).is_ok());
    }

    #[test]
    fn destroyed_ack_is_success() {
        let result = json!({ "destroyed": ["eaaaaab"], "notDestroyed": {} });
        assert!(destroyed(&result).is_ok());
    }

    #[test]
    fn not_updated_set_error_classifies() {
        let result = json!({ "notUpdated": { "eaaaaab": { "type": "stateMismatch" } } });
        let err = updated(&result).unwrap_err();
        assert_eq!(err.failure_class(), FailureClass::Conflict);
    }

    #[test]
    fn not_destroyed_set_error_classifies() {
        let result = json!({ "notDestroyed": { "eaaaaab": { "type": "forbidden" } } });
        let err = destroyed(&result).unwrap_err();
        assert_eq!(err.failure_class(), FailureClass::Permanent);
    }

    #[test]
    fn an_edit_of_a_message_that_is_gone_is_a_conflict() {
        let result = json!({ "notUpdated": { "eaaaaab": { "type": "notFound" } } });
        let err = updated(&result).unwrap_err();
        assert_eq!(err.failure_class(), FailureClass::Conflict);
    }

    #[test]
    fn a_target_named_nowhere_may_have_been_changed() {
        // Neither `updated` nor `notUpdated` mentions our id: never a false success, and no
        // statement that nothing was done.
        let result = json!({ "updated": { "other": null }, "notUpdated": {} });
        let err = updated(&result).unwrap_err();
        assert!(matches!(err, JmapError::Unconfirmed(_)), "{err}");
    }
}
