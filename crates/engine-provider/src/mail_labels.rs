//! An account's labels as a capability: [`MailLabels`], reached through
//! [`Provider::mail_labels`](crate::Provider::mail_labels).
//!
//! Putting a label on a message, or taking it off, is a message edit
//! ([`MailEdit::set_labels`](crate::MailEdit::set_labels)). This is the list itself: what the
//! account calls its labels and which colour each has, and creating, renaming, recolouring and
//! deleting one. A change goes through the outbox, because renaming or deleting a Microsoft
//! category touches every item carrying it.

use async_trait::async_trait;
use engine_core::{
    ids::AccountId,
    mail::{Label, LabelAxis, LabelColour, LabelColours, LabelId, LabelSupport, keyword_for_label},
};
use serde::{Deserialize, Serialize};

use crate::{ProviderError, ProviderResult};

/// A change to an account's list of labels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum LabelChange {
    /// Creates a label called `name`, in `colour` where the account keeps one.
    ///
    /// On an account that keeps no list ([`LabelSupport::listed`] is false) nothing is sent: the
    /// label is the keyword minted from its name
    /// ([`keyword_for_label`](engine_core::mail::keyword_for_label)), and exists once a message
    /// carries it.
    Create {
        /// Its whole name.
        name: String,
        /// Its colour, or `None` for none.
        colour: Option<LabelColour>,
    },
    /// Gives a label a new name, as [`LabelSupport::rename`] says: in place, or by re-tagging
    /// every item carrying it, after which it is a new label
    /// ([`LabelReceipt::label`]). Nothing is sent on an account that keeps names on the device.
    ///
    /// An adapter cannot tell a rename onto a name another label already has from a rename it is
    /// resuming, so it merges the items into that label (on Microsoft, where it has the old label's
    /// colour). A host refuses such a rename before it queues one.
    Rename {
        /// The label.
        target: LabelId,
        /// Its new whole name.
        name: String,
    },
    /// Gives a label another colour, or none. Nothing is sent on an account that keeps colours
    /// on the device.
    Recolour {
        /// The label.
        target: LabelId,
        /// Its new colour, or `None` for none.
        colour: Option<LabelColour>,
    },
    /// Deletes a label and takes it off every item carrying it. **The items stay**: a Gmail
    /// message filed under the label and nowhere else is then in the archive. On Gmail its
    /// sublabels stay, with their names.
    Delete {
        /// The label.
        target: LabelId,
    },
}

impl LabelChange {
    /// The label the change is to, or `None` for a create.
    #[must_use]
    pub fn target(&self) -> Option<&LabelId> {
        match self {
            Self::Create { .. } => None,
            Self::Rename { target, .. }
            | Self::Recolour { target, .. }
            | Self::Delete { target } => Some(target),
        }
    }

    /// Refuses, before anything is sent, a change `support` says the account cannot hold: a
    /// label of another axis, a name that is blank, has space at either end or is too long, or a
    /// colour outside the account's palette. Every adapter calls it first.
    ///
    /// # Errors
    ///
    /// [`ProviderError::invalid_state`] naming what is wrong.
    pub fn check(&self, support: &LabelSupport) -> ProviderResult<()> {
        if let Some(target) = self.target()
            && target.axis() != support.axis
        {
            return Err(ProviderError::invalid_state(
                "this account keeps its labels on another axis",
            ));
        }
        if support.axis == LabelAxis::Keyword {
            let minted = match self {
                Self::Create { name, .. } => Some(keyword_for_label(name).map_err(|_| refused())?),
                _ => None,
            };
            let named = self.target().into_iter().filter_map(|target| match target {
                LabelId::Keyword(keyword) => Some(keyword),
                _ => None,
            });
            if !minted.iter().chain(named).all(LabelId::is_label_keyword) {
                return Err(refused());
            }
        }
        if let Self::Create { name, .. } | Self::Rename { name, .. } = self {
            if name.trim().is_empty() || name.trim() != name {
                return Err(ProviderError::invalid_state(
                    "a label's name is blank or has space at either end",
                ));
            }
            if support
                .max_name_len
                .is_some_and(|max| name.chars().count() > max)
            {
                return Err(ProviderError::invalid_state(
                    "a label's name is longer than this account takes",
                ));
            }
        }
        if let Self::Create {
            colour: Some(colour),
            ..
        }
        | Self::Recolour {
            colour: Some(colour),
            ..
        } = self
            && let LabelColours::Palette(palette) = &support.colours
            && !palette
                .iter()
                .any(|allowed| allowed.background == colour.background)
        {
            return Err(ProviderError::invalid_state(
                "this account has no such label colour",
            ));
        }
        Ok(())
    }
}

fn refused() -> ProviderError {
    ProviderError::invalid_state("a label's keyword must not be one the protocol uses itself")
}

/// What a [`LabelChange`] came to.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct LabelReceipt {
    /// The label after the change: the one created, the renamed one (a new id where the label
    /// is its name), or `None` after a delete.
    pub label: Option<LabelId>,
}

impl LabelReceipt {
    /// A change that came to `label`.
    #[must_use]
    pub fn new(label: Option<LabelId>) -> Self {
        Self { label }
    }
}

/// An account's labels: what it lets a host do, the list, and changes to it.
///
/// An adapter whose accounts have labels implements this and answers `Some(self)` from
/// [`Provider::mail_labels`](crate::Provider::mail_labels).
#[async_trait]
pub trait MailLabels: Send + Sync {
    /// What `account` lets a host do with its labels, among them the axis a new label lives on.
    fn label_support(&self, account: &AccountId) -> LabelSupport;

    /// The account's labels as it lists them now, or none where it keeps no list
    /// ([`LabelSupport::listed`]).
    ///
    /// # Errors
    ///
    /// A classified error when the account cannot be asked.
    async fn list_labels(&self, account: &AccountId) -> ProviderResult<Vec<Label>>;

    /// Applies `change`.
    ///
    /// A retry after an attempt that was cut short finishes the job: a create meets the label
    /// it made, a re-tag finds only the items still carrying the old label, and a label that is
    /// already gone is deleted.
    ///
    /// # Errors
    ///
    /// - [`FailureClass::InvalidState`](engine_core::error::FailureClass::InvalidState) for a label
    ///   of another axis, a name the account cannot hold, or a colour outside its palette; refused
    ///   before anything is sent.
    /// - [`FailureClass::Conflict`](engine_core::error::FailureClass::Conflict) when another label
    ///   already has the name, or the label to change is gone.
    /// - One that needs confirming where some messages may have been changed
    ///   ([`Steps`](crate::Steps)); making the change again goes on from what is left.
    /// - Otherwise a classified error, with nothing changed.
    async fn change_label(
        &self,
        account: &AccountId,
        change: &LabelChange,
    ) -> ProviderResult<LabelReceipt>;
}

#[cfg(test)]
#[path = "mail_labels_tests.rs"]
mod tests;
