//! Taking a category name off every item that carries it, or putting another in its place:
//! the half of a rename or a delete that the master list cannot do (`crate::labels`).
//!
//! An item is a message (in any folder), an event (in any calendar) or a contact (in any contact
//! folder) of the mailbox; all three carry `categories` as a list of names, written whole. Each
//! collection is asked for the items carrying the name
//! (`$filter=categories/any(c:c eq '…')`), read to its end, and each item written back under the
//! `If-Match` of its read with only that name changed. A name matches ignoring case.
//!
//! **Resumable by construction.** Nothing is remembered between runs: the query finds the items
//! still carrying the name, so a run cut short is finished by asking for it again, and an item
//! changed meanwhile is read again rather than overwritten (`412`).

use engine_core::mail::Category;
use engine_provider::{ProviderError, ProviderResult, Steps};
use serde_json::{Value, json};

use crate::{
    categories::{encode, literal},
    error::GraphError,
    json::opt_str,
    principal::encode_segment,
    transport::GraphClient,
};

/// How many times an item that changed under a write is read and written again.
const ATTEMPTS: usize = 3;

/// The items a page asks for at a time.
const PAGE: usize = 100;

/// Replaces `old` with `new` on every item carrying `old`, or takes it off when `new` is `None`,
/// noting every item written in `steps`.
///
/// # Errors
///
/// The first failed request, or a retryable error for an item that kept changing; the items
/// already written stay written. A write that may have been made ends the run unconfirmed.
pub(crate) async fn retag(
    client: &GraphClient,
    old: &str,
    new: Option<&str>,
    steps: &mut Steps,
) -> ProviderResult<()> {
    for collection in collections(client).await? {
        let url = format!(
            "{collection}?$filter={}&$select=id,categories&$top={PAGE}",
            encode(&format!("categories/any(c:c eq {})", literal(old)))
        );
        // Read to the end before writing: an item leaving the filtered set would shift a
        // page link past its neighbour.
        let items = client.all_values(&url, "items carrying a category").await?;
        for item in &items {
            write(client, &collection, item, old, new, steps).await?;
        }
    }
    Ok(())
}

/// The collections to ask: the mailbox's messages, then each calendar's events, then the default
/// contacts and each contact folder's, child folders included.
async fn collections(client: &GraphClient) -> Result<Vec<String>, GraphError> {
    let mut found = vec![client.url("/messages")];
    for calendar in ids(client, &client.url("/calendars?$select=id")).await? {
        found.push(client.url(&format!("/calendars/{}/events", encode_segment(&calendar))));
    }
    found.push(client.url("/contacts"));
    let mut folders = ids(client, &client.url("/contactFolders?$select=id")).await?;
    while let Some(folder) = folders.pop() {
        let path = format!("/contactFolders/{}", encode_segment(&folder));
        found.push(client.url(&format!("{path}/contacts")));
        folders.extend(
            ids(
                client,
                &client.url(&format!("{path}/childFolders?$select=id")),
            )
            .await?,
        );
    }
    Ok(found)
}

/// The ids of the collections at `url`; none where the account may not list them (`403`, `404`),
/// since it can reach none of their items either.
async fn ids(client: &GraphClient, url: &str) -> Result<Vec<String>, GraphError> {
    let entries = match client.all_values(url, "collection list").await {
        Ok(entries) => entries,
        Err(GraphError::Status {
            status: 403 | 404, ..
        }) => return Ok(Vec::new()),
        Err(other) => return Err(other),
    };
    Ok(entries
        .iter()
        .filter_map(|entry| opt_str(entry, "id").map(str::to_owned))
        .collect())
}

/// `held` with `old` replaced by `new` where it stood (or dropped when `new` is `None`), and
/// `new` not repeated; `None` when `held` does not carry `old`.
fn replaced(held: &[String], old: &str, new: Option<&str>) -> Option<Vec<String>> {
    if !held.iter().any(|name| Category::names_match(name, old)) {
        return None;
    }
    let mut out: Vec<String> = Vec::with_capacity(held.len());
    for name in held {
        let carried = if Category::names_match(name, old) {
            new
        } else {
            Some(name.as_str())
        };
        if let Some(carried) = carried
            && !out.iter().any(|kept| Category::names_match(kept, carried))
        {
            out.push(carried.to_owned());
        }
    }
    (out != held).then_some(out)
}

pub(crate) fn held(item: &Value) -> Vec<String> {
    item.get("categories")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

/// Writes one item's change, reading the item again when it changed since it was listed.
async fn write(
    client: &GraphClient,
    collection: &str,
    listed: &Value,
    old: &str,
    new: Option<&str>,
    steps: &mut Steps,
) -> ProviderResult<()> {
    let id =
        opt_str(listed, "id").ok_or_else(|| ProviderError::permanent("a listed item had no id"))?;
    let url = format!("{collection}/{}", encode_segment(id));
    let mut item = listed.clone();
    for _ in 0..ATTEMPTS {
        // A write without the read's etag would be unguarded: read the item for one.
        if opt_str(&item, "@odata.etag").is_none() {
            item = match client.get(&format!("{url}?$select=id,categories")).await {
                Ok(read) => read,
                Err(gone) if gone.says_item_gone() => return Ok(()),
                Err(other) => return Err(other.into()),
            };
        }
        let Some(categories) = replaced(&held(&item), old, new) else {
            return Ok(());
        };
        let Some(etag) = opt_str(&item, "@odata.etag") else {
            return Err(ProviderError::retryable(
                "an item was read without its etag; read again",
            ));
        };
        let body = json!({ "categories": categories }).to_string().into_bytes();
        let sent = client
            .patch(&url, "application/json", Some(etag), body)
            .await;
        match GraphError::readable(sent) {
            Ok(_) => {
                steps.made();
                return Ok(());
            }
            // Gone since it was listed: nothing left to change.
            Err(gone) if gone.says_item_gone() => return Ok(()),
            Err(GraphError::Status { status: 412, .. }) => item = Value::Null,
            Err(other) => return Err(other.into_write_error()),
        }
    }
    Err(ProviderError::retryable(
        "an item kept changing while its categories were written",
    ))
}

#[cfg(test)]
#[path = "labels_items_tests.rs"]
mod tests;
