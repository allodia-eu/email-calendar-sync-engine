//! Labels: the tags a person puts on a message, whichever axis the provider keeps them on.
//!
//! Every mail provider offers the same thing under its own name: IMAP and JMAP **keywords**, a
//! Gmail **label**, a Microsoft **category**. They are not stored alike. A keyword is the
//! keyword axis ([`Keyword`]); a Gmail label is a mailbox the message is filed in, one whose
//! [`MailboxKind`](super::MailboxKind) is `Label`; a category is its own axis, by name
//! ([`Category`]). A [`LabelId`] names one label on whichever of the three it lives, so a host
//! reads and writes labels without asking which provider it talks to, and the store keeps each
//! fact once, on its own axis.
//!
//! Not every keyword is a label. Those beginning with `$` are the protocols' own and registered
//! ones (`$seen`, `$junk`, `$forwarded`, `$mailflagbit0`, …; RFC 8621 §4.1.1, the IANA "IMAP and
//! JMAP Keywords" registry), which a person does not set as a tag. Thunderbird's five default
//! tags are the exception: they are `$label1` to `$label5`. Thunderbird and other clients also
//! set `Junk` and `NonJunk` without the `$`; those are verdicts, not tags.

use core::{fmt, str::FromStr};
use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::{Category, Keyword, Mailbox, MailboxKind};
use crate::ids::MailboxId;

/// Keywords without a `$` that clients set as a junk verdict rather than as a tag.
const VERDICTS: [&str; 3] = ["junk", "nonjunk", "notjunk"];

/// One label, on the axis its provider keeps it.
///
/// Opaque to a host: it compares, stores and sends it back, and reads a label's name from where
/// the account lists it. Its text form (`Display`, `FromStr`, serde) is stable, so a host may
/// persist it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum LabelId {
    /// A keyword (IMAP, JMAP).
    Keyword(Keyword),
    /// A mailbox whose kind is [`MailboxKind::Label`] (Gmail).
    Mailbox(MailboxId),
    /// A category (Microsoft Graph).
    Category(Category),
}

impl LabelId {
    /// Whether `keyword` is one a person sets as a tag, rather than one of the protocols' own
    /// or a junk verdict (see the module docs).
    #[must_use]
    pub fn is_label_keyword(keyword: &Keyword) -> bool {
        let text = keyword.as_str();
        match text.strip_prefix('$') {
            Some(rest) => matches!(rest, "label1" | "label2" | "label3" | "label4" | "label5"),
            None => !VERDICTS.contains(&text),
        }
    }
}

impl LabelId {
    /// Whether this id names something a person applies as a label: a keyword must be one
    /// [`is_label_keyword`](Self::is_label_keyword) says is a tag and no system keyword; a mailbox
    /// or a category always is. A rule applies only such labels.
    #[must_use]
    pub fn is_applicable(&self) -> bool {
        match self {
            Self::Keyword(keyword) => {
                keyword.as_system().is_none() && Self::is_label_keyword(keyword)
            }
            Self::Mailbox(_) | Self::Category(_) => true,
        }
    }
}

impl fmt::Display for LabelId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Keyword(keyword) => write!(f, "keyword:{}", keyword.as_str()),
            Self::Mailbox(mailbox) => write!(f, "mailbox:{}", mailbox.as_str()),
            Self::Category(category) => write!(f, "category:{}", category.as_str()),
        }
    }
}

/// Error returned when a [`LabelId`]'s text form does not parse.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("not a label id: {0}")]
pub struct LabelIdError(String);

impl FromStr for LabelId {
    type Err = LabelIdError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let refused = || LabelIdError(text.to_owned());
        let (axis, value) = text.split_once(':').ok_or_else(refused)?;
        match axis {
            "keyword" => Keyword::new(value)
                .map(Self::Keyword)
                .map_err(|_| refused()),
            "mailbox" => MailboxId::try_from(value)
                .map(Self::Mailbox)
                .map_err(|_| refused()),
            "category" => Category::new(value)
                .map(Self::Category)
                .map_err(|_| refused()),
            _ => Err(refused()),
        }
    }
}

impl TryFrom<String> for LabelId {
    type Error = LabelIdError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse()
    }
}

impl From<LabelId> for String {
    fn from(value: LabelId) -> Self {
        value.to_string()
    }
}

/// The mailboxes of one account that are labels, for reading a message's labels off its
/// filing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LabelMailboxes(BTreeSet<MailboxId>);

impl LabelMailboxes {
    /// The label mailboxes among `mailboxes`, an account's mailbox list.
    #[must_use]
    pub fn of<'a>(mailboxes: impl IntoIterator<Item = &'a Mailbox>) -> Self {
        Self(
            mailboxes
                .into_iter()
                .filter(|mailbox| mailbox.kind == MailboxKind::Label)
                .map(|mailbox| mailbox.id.clone())
                .collect(),
        )
    }

    /// Whether `mailbox` is a label.
    #[must_use]
    pub fn contains(&self, mailbox: &MailboxId) -> bool {
        self.0.contains(mailbox)
    }

    /// A message's labels, from its three axes: the label keywords among `keywords`, the label
    /// mailboxes among `mailboxes`, and every one of `categories`. Sorted, without repeats.
    #[must_use]
    pub fn labels_of<'a>(
        &self,
        keywords: impl IntoIterator<Item = &'a Keyword>,
        mailboxes: impl IntoIterator<Item = &'a MailboxId>,
        categories: impl IntoIterator<Item = &'a Category>,
    ) -> Vec<LabelId> {
        let keywords = keywords
            .into_iter()
            .filter(|keyword| LabelId::is_label_keyword(keyword))
            .cloned()
            .map(LabelId::Keyword);
        let mailboxes = mailboxes
            .into_iter()
            .filter(|mailbox| self.contains(mailbox))
            .cloned()
            .map(LabelId::Mailbox);
        let categories = categories.into_iter().cloned().map(LabelId::Category);
        keywords
            .chain(mailboxes)
            .chain(categories)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }
}

#[cfg(test)]
#[path = "label_tests.rs"]
mod tests;
