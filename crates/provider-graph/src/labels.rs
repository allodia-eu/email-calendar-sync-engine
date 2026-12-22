//! An account's labels over Microsoft Graph, as the neutral [`MailLabels`]: the mailbox's master
//! category list (`{root}/outlook/masterCategories`), `{root}` the client's principal, so the
//! signed-in user and a shared mailbox each read and change their own list
//! (`graph.md`, "Labels").
//!
//! A label is a category **name**. The master list gives a name a colour; a message, event or
//! contact carries the name itself, and one whose name is not in the list is drawn uncoloured.
//! Names match ignoring case ([`Category::names_match`]).
//!
//! - **Rename is never `PATCH displayName`.** Graph answers it `200` and changes nothing
//!   (`MICROSOFT-3`). A rename creates the new name with the old colour, re-tags every message,
//!   event and contact carrying the old one (`crate::labels_items`), then deletes the old entry.
//!   Each step finds its own work done, so asking again after a cut-short run finishes it.
//! - **Delete strips the name from every item first**, so nothing is left drawn uncoloured, and
//!   treats an entry that is already gone as deleted.
//! - **Neither is started again by itself once a step was made** ([`Steps`]): by then somebody may
//!   have put the name back on an item, and a second run would take it off.
//! - **A create meets its own earlier attempt:** a name already in the list in the colour asked for
//!   is the label created, whether Graph said `409` or the list had it already.
//!
//! The colours are the presets Graph offers (`crate::labels_palette`); no name length is limited
//! here, since Graph documents none.

use async_trait::async_trait;
use engine_core::{
    ids::AccountId,
    mail::{Category, Label, LabelAxis, LabelColour, LabelId, LabelRename, LabelSupport},
};
use engine_provider::{
    LabelChange, LabelReceipt, MailLabels, ProviderError, ProviderResult, Steps,
};
use serde_json::{Value, json};

use crate::{
    error::GraphError, json::opt_str, labels_items, labels_palette, principal::encode_segment,
    provider::GraphProvider, transport::GraphClient,
};

const MASTER: &str = "/outlook/masterCategories";

/// One entry of the master list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Master {
    id: String,
    name: String,
    colour: Option<LabelColour>,
}

impl Master {
    fn read(entry: &Value) -> Option<Self> {
        Some(Self {
            id: opt_str(entry, "id")?.to_owned(),
            name: opt_str(entry, "displayName")?.to_owned(),
            colour: opt_str(entry, "color").and_then(labels_palette::colour),
        })
    }
}

/// The mailbox's master list as Graph holds it now.
pub(crate) async fn read_master(client: &GraphClient) -> Result<Vec<Master>, GraphError> {
    let entries = client
        .all_values(&client.url(MASTER), "master category list")
        .await?;
    Ok(entries.iter().filter_map(Master::read).collect())
}

fn find<'a>(list: &'a [Master], name: &str) -> Option<&'a Master> {
    list.iter()
        .find(|entry| Category::names_match(&entry.name, name))
}

fn name_of(target: &LabelId) -> ProviderResult<&str> {
    match target {
        LabelId::Category(category) => Ok(category.as_str()),
        _ => Err(ProviderError::invalid_state(
            "this account keeps its labels on another axis",
        )),
    }
}

fn gone() -> ProviderError {
    ProviderError::conflict("the label is no longer in the account's list")
}

fn id_of(name: &str) -> ProviderResult<LabelId> {
    Category::new(name)
        .map(LabelId::Category)
        .map_err(|err| ProviderError::invalid_state(err.to_string()))
}

/// The preset to send for `colour`; a colour outside the palette is refused (`check` has
/// already refused it, so this guards a caller that skipped the check).
fn wire(colour: Option<&LabelColour>) -> ProviderResult<&'static str> {
    labels_palette::preset(colour)
        .ok_or_else(|| ProviderError::invalid_state("this account has no such label colour"))
}

async fn create(
    client: &GraphClient,
    name: &str,
    colour: Option<&LabelColour>,
) -> ProviderResult<()> {
    let body = json!({ "displayName": name, "color": wire(colour)? });
    let sent = client
        .post(
            &client.url(MASTER),
            "application/json",
            body.to_string().into_bytes(),
        )
        .await;
    match GraphError::readable(sent) {
        Ok(_) => Ok(()),
        Err(GraphError::Status { status: 409, .. }) => {
            // The name is taken: by the label asked for, if it has that colour, and by another
            // label if not.
            let list = read_master(client).await?;
            match find(&list, name) {
                Some(entry) if entry.colour.as_ref() == colour => Ok(()),
                Some(_) => Err(ProviderError::conflict("another label has that name")),
                None => Err(ProviderError::retryable(
                    "the label was refused as a duplicate and is not in the list; try again",
                )),
            }
        }
        Err(other) => Err(other.into_write_error()),
    }
}

async fn recolour(
    client: &GraphClient,
    name: &str,
    colour: Option<&LabelColour>,
) -> ProviderResult<()> {
    let list = read_master(client).await?;
    let entry = find(&list, name).ok_or_else(gone)?;
    let body = json!({ "color": wire(colour)? });
    let sent = client
        .patch(
            &client.url(&format!("{MASTER}/{}", encode_segment(&entry.id))),
            "application/json",
            None,
            body.to_string().into_bytes(),
        )
        .await;
    GraphError::optional_answer(sent).map(|_| ())
}

/// Deletes `name`'s master entry; one already gone is deleted.
async fn remove_entry(client: &GraphClient, name: &str) -> ProviderResult<()> {
    let list = read_master(client).await?;
    let Some(entry) = find(&list, name) else {
        return Ok(());
    };
    match client
        .delete(
            &client.url(&format!("{MASTER}/{}", encode_segment(&entry.id))),
            None,
        )
        .await
    {
        Ok(()) => Ok(()),
        Err(gone) if gone.says_item_gone() => Ok(()),
        Err(other) => Err(other.into_write_error()),
    }
}

async fn rename(
    client: &GraphClient,
    old: &str,
    new: &str,
    steps: &mut Steps,
) -> ProviderResult<()> {
    if old == new {
        return Ok(());
    }
    let list = read_master(client).await?;
    // A name already in the list in the old colour is taken to be the half-made result of an
    // earlier attempt of this rename, and the items are merged into it; a host refuses a rename
    // onto a name another label has before it queues one.
    match (find(&list, old), find(&list, new)) {
        (None, None) => return Err(gone()),
        // A run cut short after its last step: the new name is there and the old one is not.
        (None, Some(_)) => return Ok(()),
        (Some(before), Some(after)) if before.colour != after.colour => {
            return Err(ProviderError::conflict("another label has that name"));
        }
        (Some(_), Some(_)) => {}
        (Some(before), None) => {
            create(client, new, before.colour.as_ref()).await?;
            steps.made();
        }
    }
    labels_items::retag(client, old, Some(new), steps).await?;
    remove_entry(client, old).await
}

async fn delete(client: &GraphClient, name: &str, steps: &mut Steps) -> ProviderResult<()> {
    labels_items::retag(client, name, None, steps).await?;
    remove_entry(client, name).await
}

impl GraphProvider {
    /// Refuses a change that would make or touch a category under a registered keyword's name:
    /// messages carrying it are read as the keyword, so such a label would not show in the list.
    fn refuse_keyword_name(&self, change: &LabelChange) -> ProviderResult<()> {
        let named = |name: &str| self.categories.is_keyword_name(name);
        let target = match change {
            LabelChange::Create { name, .. } => Some(name.as_str()),
            LabelChange::Rename { target, name } => Some(if named(name) {
                name.as_str()
            } else {
                name_of(target)?
            }),
            LabelChange::Recolour { target, .. } | LabelChange::Delete { target } => {
                Some(name_of(target)?)
            }
            _ => None,
        };
        match target {
            Some(name) if named(name) => Err(ProviderError::invalid_state(
                "that name stands for a keyword",
            )),
            _ => Ok(()),
        }
    }
}

#[async_trait]
impl MailLabels for GraphProvider {
    fn label_support(&self, _account: &AccountId) -> LabelSupport {
        LabelSupport::listed(
            LabelAxis::Category,
            LabelRename::Retag,
            labels_palette::palette(),
        )
    }

    async fn list_labels(&self, _account: &AccountId) -> ProviderResult<Vec<Label>> {
        read_master(self.client())
            .await?
            .into_iter()
            .filter(|entry| !self.categories.is_keyword_name(&entry.name))
            .map(|entry| Ok(Label::new(id_of(&entry.name)?, entry.name).with_colour(entry.colour)))
            .collect()
    }

    async fn change_label(
        &self,
        account: &AccountId,
        change: &LabelChange,
    ) -> ProviderResult<LabelReceipt> {
        change.check(&self.label_support(account))?;
        self.refuse_keyword_name(change)?;
        let client = self.client();
        match change {
            LabelChange::Create { name, colour } => {
                create(client, name, colour.as_ref()).await?;
                Ok(LabelReceipt::new(Some(id_of(name)?)))
            }
            LabelChange::Recolour { target, colour } => {
                recolour(client, name_of(target)?, colour.as_ref()).await?;
                Ok(LabelReceipt::new(Some(target.clone())))
            }
            LabelChange::Rename { target, name } => {
                let old = name_of(target)?;
                if old != name && Category::names_match(old, name) {
                    return Err(ProviderError::invalid_state(
                        "Microsoft keeps category names ignoring case",
                    ));
                }
                let mut steps = Steps::default();
                let renamed = rename(client, old, name, &mut steps).await;
                steps.end(renamed)?;
                Ok(LabelReceipt::new(Some(id_of(name)?)))
            }
            LabelChange::Delete { target } => {
                let mut steps = Steps::default();
                let deleted = delete(client, name_of(target)?, &mut steps).await;
                steps.end(deleted)?;
                Ok(LabelReceipt::new(None))
            }
            _ => Err(ProviderError::invalid_state("an unknown label change")),
        }
    }
}

#[cfg(test)]
#[path = "labels_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "labels_retry_tests.rs"]
mod retry_tests;

#[cfg(test)]
#[path = "labels_named_tests.rs"]
mod named_tests;
