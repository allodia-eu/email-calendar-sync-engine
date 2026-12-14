//! Renaming or removing one label on every stored message: [`LabelRewrite`].

use engine_core::{mail::LabelId, search_index::MembershipKind};

/// What becomes of the value of one membership row when a label is renamed or deleted.
///
/// Only the axes a message holds by value are rewritten: a keyword matches exactly, a category
/// ignoring case (as the account matches them). A label that is a mailbox (Gmail) is left to the
/// next sync, because the store cannot tell it from a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelRewrite {
    kind: MembershipKind,
    from: String,
    to: Option<String>,
}

impl LabelRewrite {
    /// The rewrite of `from` into `to`, or into nothing when `to` is `None`. `None` when there
    /// is nothing to rewrite by value: `from` is a mailbox, or `to` is on another axis.
    #[must_use]
    pub fn new(from: &LabelId, to: Option<&LabelId>) -> Option<Self> {
        let (kind, from, to) = match (from, to) {
            (LabelId::Keyword(from), None) => (MembershipKind::Keyword, from.as_str(), None),
            (LabelId::Keyword(from), Some(LabelId::Keyword(to))) => {
                (MembershipKind::Keyword, from.as_str(), Some(to.as_str()))
            }
            (LabelId::Category(from), None) => (MembershipKind::Category, from.as_str(), None),
            (LabelId::Category(from), Some(LabelId::Category(to))) => {
                (MembershipKind::Category, from.as_str(), Some(to.as_str()))
            }
            _ => return None,
        };
        Some(Self {
            kind,
            from: from.to_owned(),
            to: to.map(str::to_owned),
        })
    }

    /// The membership axis the rewrite touches.
    #[must_use]
    pub fn kind(&self) -> MembershipKind {
        self.kind
    }

    /// What a stored `value` on [`kind`](Self::kind) becomes: `None` when it is not the label,
    /// `Some(None)` when it is to be removed, `Some(Some(new))` when it is renamed.
    #[must_use]
    pub fn apply(&self, value: &str) -> Option<Option<&str>> {
        let matches = match self.kind {
            MembershipKind::Category => engine_core::mail::Category::names_match(&self.from, value),
            _ => self.from == value,
        };
        matches.then_some(self.to.as_deref())
    }
}
