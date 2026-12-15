//! A Gmail account's labels as the neutral [`MailLabels`]: the user labels of `users.labels.list`
//! with their colours, and creating, recolouring, renaming and deleting one (`google.md`,
//! "Labels").
//!
//! A label is a mailbox id. Its name is the whole `/`-joined path, so a label nests under another
//! only by name and a rename carries every label beneath it (`crate::labels_write`). A delete
//! takes the label alone off every message; its sublabels stay, and Gmail keeps the mail in All
//! Mail.
//!
//! The colours are the pairs Gmail's API takes (`color.backgroundColor` and `color.textColor`,
//! each from a fixed set). A name is at most 225 characters.

use async_trait::async_trait;
use engine_core::{
    ids::{AccountId, MailboxId},
    mail::{Label, LabelAxis, LabelColour, LabelId, LabelRename, LabelSupport, Rgb},
};
use engine_provider::{LabelChange, LabelReceipt, MailLabels, ProviderError, ProviderResult};
use serde_json::{Value, json};

use crate::{
    error::GoogleError,
    labels_write::{self, Label as Raw},
    provider::GmailProvider,
    transport::GoogleClient,
};

/// The background colours Gmail's API accepts for a label.
const BACKGROUNDS: &[&str] = &[
    "#000000", "#434343", "#666666", "#999999", "#cccccc", "#efefef", "#f3f3f3", "#ffffff",
    "#fb4c2f", "#ffad47", "#fad165", "#16a766", "#43d692", "#4a86e8", "#a479e2", "#f691b3",
    "#f6c5be", "#ffe6c7", "#fef1d1", "#b9e4d0", "#c6f3de", "#c9daf8", "#e4d7f5", "#fcdee8",
    "#efa093", "#ffd6a2", "#fce8b3", "#89d3b2", "#a0eac9", "#a4c2f4", "#d0bcf1", "#fbc8d9",
    "#e66550", "#ffbc6b", "#fcda83", "#44b984", "#68dfa9", "#6d9eeb", "#b694e8", "#f7a7c0",
    "#cc3a21", "#eaa041", "#f2c960", "#149e60", "#3dc789", "#3c78d8", "#8e63ce", "#e07798",
    "#ac2b16", "#cf8933", "#d5ae49", "#0b804b", "#2a9c68", "#285bac", "#653e9b", "#b65775",
    "#822111", "#a46a21", "#aa8831", "#076239", "#1a764d", "#1c4587", "#41236d", "#83334c",
];

/// The longest whole name `labels.create` and `labels.patch` take, in characters (measured: a
/// longer one is `400 invalidArgument`).
const MAX_NAME: usize = 225;

const BLACK: Rgb = Rgb::new(0, 0, 0);
const WHITE: Rgb = Rgb::new(255, 255, 255);

/// The text colour drawn on `background`: black on a light one, white on a dark one.
fn text_on(background: Rgb) -> Rgb {
    let [red, green, blue] = background.components().map(u32::from);
    if (299 * red + 587 * green + 114 * blue) / 1000 > 140 {
        BLACK
    } else {
        WHITE
    }
}

/// The pairs a label may have: each background with the text that reads on it.
pub(crate) fn palette() -> Vec<LabelColour> {
    BACKGROUNDS
        .iter()
        .filter_map(|hex| hex.parse::<Rgb>().ok())
        .map(|background| LabelColour::new(background).with_text(text_on(background)))
        .collect()
}

/// The colour of a `labels.list` entry, or `None` for a label without one or with one that is not
/// a `#rrggbb` pair.
pub(crate) fn colour_of(entry: &Value) -> Option<LabelColour> {
    let color = entry.get("color")?;
    let part = |key: &str| color.get(key)?.as_str()?.parse::<Rgb>().ok();
    Some(LabelColour::new(part("backgroundColor")?).with_text(part("textColor")?))
}

/// What `labels.create` and `labels.patch` take for `colour`: the pair, or `null` to clear. The
/// text colour is the one given when Gmail allows it, and the one that reads on the background
/// otherwise; a background outside the list is refused.
fn wire(colour: Option<&LabelColour>) -> ProviderResult<Value> {
    let Some(colour) = colour else {
        return Ok(Value::Null);
    };
    if !allowed(colour.background) {
        return Err(ProviderError::invalid_state(
            "this account has no such label colour",
        ));
    }
    let text = colour
        .text
        .filter(|text| allowed(*text))
        .unwrap_or_else(|| text_on(colour.background));
    Ok(json!({ "backgroundColor": colour.background.to_string(), "textColor": text.to_string() }))
}

fn allowed(colour: Rgb) -> bool {
    BACKGROUNDS
        .iter()
        .any(|hex| hex.parse::<Rgb>().is_ok_and(|allowed| allowed == colour))
}

fn mailbox_of(target: &LabelId) -> ProviderResult<&MailboxId> {
    match target {
        LabelId::Mailbox(id) => Ok(id),
        _ => Err(ProviderError::invalid_state(
            "this account keeps its labels on another axis",
        )),
    }
}

fn find<'a>(all: &'a [Raw], target: &LabelId) -> ProviderResult<&'a Raw> {
    labels_write::user_label(all, mailbox_of(target)?)
}

async fn create(
    client: &GoogleClient,
    all: &[Raw],
    name: &str,
    colour: Option<&LabelColour>,
) -> ProviderResult<LabelId> {
    // Gmail compares names ignoring case, and a system label's name is taken in any case.
    if let Some(existing) = all
        .iter()
        .find(|label| label.name.to_lowercase() == name.to_lowercase())
    {
        // The label an earlier attempt of this create made has the name and the colour asked
        // for; anything else is somebody else's.
        let same =
            |a: &Option<LabelColour>| a.map(|c| c.background) == colour.map(|c| c.background);
        if !existing.user || existing.name != name || !same(&existing.colour) {
            return Err(ProviderError::conflict("another label has that name"));
        }
        return id_of(&existing.id);
    }
    let wire = colour.map(|_| wire(colour)).transpose()?;
    let receipt = labels_write::create_named(client, name, wire).await?;
    let id = receipt
        .mailbox
        .ok_or_else(|| ProviderError::from(GoogleError::protocol("labels.create gave no id")))?;
    Ok(LabelId::Mailbox(id))
}

fn id_of(id: &str) -> ProviderResult<LabelId> {
    MailboxId::try_from(id)
        .map(LabelId::Mailbox)
        .map_err(|_| GoogleError::protocol("a label with an empty id").into())
}

async fn recolour(
    client: &GoogleClient,
    all: &[Raw],
    target: &LabelId,
    colour: Option<&LabelColour>,
) -> ProviderResult<()> {
    let label = find(all, target)?;
    let body = labels_write::encode(&json!({ "color": wire(colour)? }))?;
    match client
        .patch(
            &client.url(&format!("/gmail/v1/users/me/labels/{}", label.id)),
            "application/json",
            None,
            body,
        )
        .await
    {
        Ok(_) => Ok(()),
        Err(GoogleError::Status { status: 404, .. }) => {
            Err(ProviderError::conflict("the label is gone"))
        }
        Err(other) => Err(other.into()),
    }
}

/// Deletes the label alone: its sublabels stay, with their names, and the mail stays in All Mail.
/// A label already gone is deleted.
async fn delete(client: &GoogleClient, all: &[Raw], target: &MailboxId) -> ProviderResult<()> {
    let Some(label) = all.iter().find(|label| label.id == target.as_str()) else {
        return Ok(());
    };
    if !label.user {
        return Err(ProviderError::invalid_state(
            "a system label cannot be changed",
        ));
    }
    labels_write::remove_labels(client, &[label]).await
}

impl GmailProvider {
    /// Refuses a change that would make or touch a label standing for a registered keyword:
    /// such a label is read back as the keyword, so a label created or renamed to one of its
    /// names would vanish from the list, and one renamed or deleted would lose the keyword.
    /// A rename or delete reaches every label beneath the target, so one of those counts too.
    fn refuse_keyword_label(&self, all: &[Raw], change: &LabelChange) -> ProviderResult<()> {
        let labels = self.labels();
        let refused = || ProviderError::invalid_state("that name stands for a keyword");
        let named = |name: &str| labels.is_keyword_name(name);
        let touches = |target: &LabelId, whole_tree: bool| {
            let LabelId::Mailbox(id) = target else {
                return false;
            };
            let Some(label) = all.iter().find(|label| label.id == id.as_str()) else {
                return false;
            };
            if whole_tree {
                labels_write::subtree(all, label)
                    .iter()
                    .any(|label| named(&label.name))
            } else {
                named(&label.name)
            }
        };
        let standing = match change {
            LabelChange::Create { name, .. } => named(name),
            LabelChange::Rename { target, name } => named(name) || touches(target, true),
            LabelChange::Delete { target } => touches(target, true),
            LabelChange::Recolour { target, .. } => touches(target, false),
            _ => false,
        };
        if standing { Err(refused()) } else { Ok(()) }
    }
}

#[async_trait]
impl MailLabels for GmailProvider {
    fn label_support(&self, _account: &AccountId) -> LabelSupport {
        LabelSupport::listed(LabelAxis::Mailbox, LabelRename::InPlace, palette())
            .with_nesting('/')
            .with_max_name_len(MAX_NAME)
    }

    async fn list_labels(&self, _account: &AccountId) -> ProviderResult<Vec<Label>> {
        let all = labels_write::labels(self.client()).await?;
        all.into_iter()
            .filter(|label| label.user && !self.labels().is_keyword_name(&label.name))
            .map(|label| Ok(Label::new(id_of(&label.id)?, label.name).with_colour(label.colour)))
            .collect()
    }

    async fn change_label(
        &self,
        account: &AccountId,
        change: &LabelChange,
    ) -> ProviderResult<LabelReceipt> {
        change.check(&self.label_support(account))?;
        let client = self.client();
        let all = labels_write::labels(client).await?;
        self.refuse_keyword_label(&all, change)?;
        match change {
            LabelChange::Create { name, colour } => {
                let id = create(client, &all, name, colour.as_ref()).await?;
                Ok(LabelReceipt::new(Some(id)))
            }
            LabelChange::Recolour { target, colour } => {
                recolour(client, &all, target, colour.as_ref()).await?;
                Ok(LabelReceipt::new(Some(target.clone())))
            }
            LabelChange::Rename { target, name } => {
                let label = find(&all, target)?;
                labels_write::rename_tree(client, &all, label, name).await?;
                Ok(LabelReceipt::new(Some(target.clone())))
            }
            LabelChange::Delete { target } => {
                delete(client, &all, mailbox_of(target)?).await?;
                Ok(LabelReceipt::new(None))
            }
            _ => Err(ProviderError::invalid_state("an unknown label change")),
        }
    }
}

#[cfg(test)]
#[path = "labels_list_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "labels_named_tests.rs"]
mod named_tests;
