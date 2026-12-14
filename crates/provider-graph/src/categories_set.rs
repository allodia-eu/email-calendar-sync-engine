//! Adding categories to one message and removing them from it ([`MailEdit::SetCategories`]).
//!
//! Graph writes `categories` whole, so the edit reads the list the message carries and writes it
//! back with only the names it was given changed. Names match ignoring case, as Outlook matches
//! a message's categories against the master list. The write is under the read's `If-Match`: a
//! message another client changed in between is answered `412`, and another attempt reads the
//! list again rather than writing over that change.
//!
//! [`MailEdit::SetCategories`]: engine_provider::MailEdit::SetCategories

use std::collections::BTreeSet;

use engine_core::{ids::ProviderKey, mail::Category};
use engine_provider::{MailEditReceipt, ProviderError, ProviderResult};
use serde_json::{Value, json};

use crate::{categories::held_categories, error::GraphError, transport::GraphClient};

/// Adds `add` to the categories `target` carries and removes `remove`, leaving every other
/// category where it is. Sends nothing when the list would not change. Graph answers every message
/// read with an `@odata.etag`; a read without one would leave the write unguarded.
///
/// # Errors
///
/// A retryable [`ProviderError`] when the message changed after its categories were read;
/// otherwise the classification of the failed request.
pub(crate) async fn set_categories(
    client: &GraphClient,
    target: &ProviderKey,
    add: &BTreeSet<Category>,
    remove: &BTreeSet<Category>,
) -> ProviderResult<MailEditReceipt> {
    let url = client.url(&format!("/messages/{}", target.as_str()));
    let doc = client.get(&format!("{url}?$select=id,categories")).await?;
    let etag = doc.get("@odata.etag").and_then(Value::as_str);
    // A read that does not say what the message carries is not an empty list: writing back over it
    // would take every category the message has off.
    let held = held_categories(Some(&doc)).ok_or_else(|| {
        ProviderError::retryable("the message was read without its categories; read again")
    })?;
    let changed = changed(&held, add, remove);
    if changed == held {
        return Ok(MailEditReceipt::new(target.clone()));
    }
    let body = json!({ "categories": changed }).to_string().into_bytes();
    client
        .patch(&url, "application/json", etag, body)
        .await
        .map_err(|err| match err {
            changed @ GraphError::Status { status: 412, .. } => changed.carrying(
                ProviderError::retryable("the message changed while its categories were set"),
            ),
            other => other.into(),
        })?;
    Ok(MailEditReceipt::new(target.clone()))
}

/// `held` without the names in `remove` and with those in `add` it does not already carry, in
/// any case, appended in order.
fn changed(held: &[String], add: &BTreeSet<Category>, remove: &BTreeSet<Category>) -> Vec<String> {
    let mut changed: Vec<String> = held
        .iter()
        .filter(|name| !remove.iter().any(|gone| gone.same_name(name)))
        .cloned()
        .collect();
    for category in add {
        if !changed.iter().any(|name| category.same_name(name)) {
            changed.push(category.as_str().to_owned());
        }
    }
    changed
}

#[cfg(test)]
#[path = "categories_set_tests.rs"]
mod tests;
