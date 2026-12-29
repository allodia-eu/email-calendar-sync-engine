//! Which mailboxes a move, a report or a permanent delete takes a message out of.
//!
//! Written here once, beside the writes themselves, for a list that shows a queued write before the
//! server has answered. An adapter that changes what it sends for one changes this too.

use engine_core::{
    ids::MailboxId,
    mail::{Mailbox, MailboxKind, MailboxRole},
};

use crate::{MailEdit, MessageReport};

/// A write that takes a message out of mailboxes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MailRemoval {
    /// [`MailEdit::MoveTo`].
    Move {
        /// The mailbox it names as the one to leave.
        source: Option<MailboxId>,
        /// Where the message goes.
        destination: MailboxId,
    },
    /// A [`MessageReport`].
    Report {
        /// Where the message goes.
        destination: MailboxId,
    },
    /// [`MailEdit::Delete`].
    Delete,
}

/// An account's mailboxes, and what a message's membership of them means to a write.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FilingRules {
    /// Whether the account files by label
    /// ([`SyncScope::files_by_label`](engine_core::sync::SyncScope::files_by_label)).
    pub by_label: bool,
    /// The account's mailboxes. One that is missing is taken for a folder without a role.
    pub mailboxes: Vec<Mailbox>,
}

impl MailRemoval {
    /// The removal `edit` makes, or `None` for a change of keywords or labels.
    #[must_use]
    pub fn of_edit(edit: &MailEdit) -> Option<Self> {
        match edit {
            MailEdit::MoveTo {
                destination,
                source,
                ..
            } => Some(Self::Move {
                source: source.clone(),
                destination: destination.clone(),
            }),
            MailEdit::Delete { .. } => Some(Self::Delete),
            MailEdit::SetKeywords { .. }
            | MailEdit::SetMailboxes { .. }
            | MailEdit::SetCategories { .. } => None,
        }
    }

    /// The removal `report` makes.
    #[must_use]
    pub fn of_report(report: &MessageReport) -> Self {
        Self::Report {
            destination: report.destination.clone(),
        }
    }

    /// Where the message goes: `None` for a delete.
    #[must_use]
    pub fn destination(&self) -> Option<&MailboxId> {
        match self {
            Self::Move { destination, .. } | Self::Report { destination } => Some(destination),
            Self::Delete => None,
        }
    }

    /// Whether this takes a message filed in `filed` out of `mailbox`, on an account of `rules`.
    /// Never out of its own destination. Where it is not known what a server does with a mailbox,
    /// the answer is yes: the next sync shows the message again if it stayed.
    #[must_use]
    pub fn takes_out_of(
        &self,
        mailbox: &MailboxId,
        filed: &[MailboxId],
        rules: &FilingRules,
    ) -> bool {
        if self.destination() == Some(mailbox) {
            return false;
        }
        if rules.by_label {
            return self.takes_off_label(mailbox, rules);
        }
        match self {
            Self::Move {
                source: Some(source),
                ..
            } => source == mailbox,
            Self::Move { source: None, .. } | Self::Report { .. } => true,
            // Out of Trash alone for a message in Trash and elsewhere.
            Self::Delete => {
                let is_trash = |id: &MailboxId| rules.role(id) == Some(&MailboxRole::Trash);
                is_trash(mailbox) || !filed.iter().any(is_trash)
            }
        }
    }

    /// [`takes_out_of`](Self::takes_out_of) where a mailbox is a label. A move to Trash and a
    /// report put one label on, and the server takes the place labels off itself, but neither a
    /// person's own nor Sent. Any other move names the labels it takes off, which Sent and Drafts
    /// cannot be; the Inbox goes too on a move to the archive or to Junk. The archive is where a
    /// message without a label is, so any destination ends it.
    fn takes_off_label(&self, mailbox: &MailboxId, rules: &FilingRules) -> bool {
        let role = rules.role(mailbox);
        let to = self.destination().and_then(|id| rules.role(id));
        match self {
            Self::Delete => true,
            Self::Move { source, .. } if to != Some(&MailboxRole::Trash) => match role {
                Some(MailboxRole::Sent | MailboxRole::Drafts) => false,
                Some(MailboxRole::Archive) => true,
                Some(MailboxRole::Inbox)
                    if matches!(to, Some(MailboxRole::Archive | MailboxRole::Junk)) =>
                {
                    true
                }
                _ => source.as_ref().is_none_or(|source| source == mailbox),
            },
            Self::Move { .. } | Self::Report { .. } => {
                role != Some(&MailboxRole::Sent) && !rules.is_label(mailbox)
            }
        }
    }
}

impl FilingRules {
    fn find(&self, id: &MailboxId) -> Option<&Mailbox> {
        self.mailboxes.iter().find(|mailbox| mailbox.id == *id)
    }

    fn role(&self, id: &MailboxId) -> Option<&MailboxRole> {
        self.find(id)?.role.as_ref()
    }

    fn is_label(&self, id: &MailboxId) -> bool {
        self.find(id)
            .is_some_and(|mailbox| mailbox.kind == MailboxKind::Label)
    }
}

#[cfg(test)]
#[path = "mail_removal_tests.rs"]
mod tests;
