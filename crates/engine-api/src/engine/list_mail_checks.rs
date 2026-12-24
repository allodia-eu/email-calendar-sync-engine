//! What is kept of the pages of a list, and whether they were what [`QueryPage`] says.

use std::collections::{BTreeMap, BTreeSet};

use engine_core::{
    ids::{AccountId, MailboxId},
    mail::MailPosition,
};

use super::fakes::Filed;
#[allow(unused_imports, reason = "named by the docs")]
use crate::{MailSource, QueryPage};

/// One row given.
pub(super) struct Given {
    pub(super) turn: usize,
    pub(super) position: MailPosition,
    pub(super) account: AccountId,
    /// Where the answerer had it filed.
    pub(super) mailboxes: BTreeSet<MailboxId>,
}

/// What a page read of one mailbox.
pub(super) struct Read {
    pub(super) turn: usize,
    pub(super) source: MailSource,
    pub(super) from: Option<MailPosition>,
    /// Its place after the page.
    pub(super) to: Option<MailPosition>,
    /// Whether the page ended the list, and so read every mailbox to its end.
    pub(super) is_last: bool,
    /// The account's mail as the answerer had it.
    pub(super) view: Vec<Filed>,
}

impl Read {
    /// Whether the mailbox was read past `position` by this page.
    fn passed(&self, position: &MailPosition) -> bool {
        let below = self.from.as_ref().is_none_or(|from| position < from);
        let above = self.is_last || self.to.as_ref().is_some_and(|to| position >= to);
        below && above
    }

    /// Whether the answerer had a message of `position` in `mailbox`.
    fn had(&self, position: &MailPosition, mailbox: &MailSource) -> bool {
        let mut view = self.view.iter();
        view.any(|m| m.is_in(mailbox) && m.row().position() == *position)
    }
}

#[derive(Default)]
pub(super) struct Kept {
    pub(super) given: Vec<Given>,
    pub(super) reads: Vec<Read>,
    /// The pages that reached above another.
    pub(super) flagged: BTreeSet<usize>,
}

impl Kept {
    pub(super) fn has_given(&self, account: &AccountId, position: &MailPosition) -> bool {
        let mut given = self.given.iter();
        given.any(|row| row.account == *account && row.position == *position)
    }

    /// The pages up to the first flagged one are one sorted list.
    pub(super) fn check_order(&self, seed: u64) {
        let flagged = self.flagged.first().copied().unwrap_or(usize::MAX);
        let place = |row: &Given| (row.position.clone(), row.account.clone());
        let until = self.given.iter().filter(|row| row.turn < flagged);
        assert!(until.map(place).is_sorted_by(|a, b| a > b), "seed {seed}");
    }

    /// A message comes again only on a flagged page, and from an answerer that no longer has it in
    /// a mailbox it was in the first time.
    pub(super) fn check_repeats(&self, seed: u64) {
        for (n, again) in self.given.iter().enumerate() {
            let same =
                |row: &&Given| row.account == again.account && row.position == again.position;
            for before in self.given[..n].iter().filter(same) {
                let what = format!("seed {seed}: {:?}", again.position);
                assert!(self.flagged.contains(&again.turn), "{what}");
                assert!(!before.mailboxes.is_subset(&again.mailboxes), "{what}");
            }
        }
    }

    /// A message its mailbox had when that part of it was read is given, by then. The exception is
    /// on a flagged page: one the answerer also has in a mailbox that did not have it when that
    /// was read. Once left out, it is left out of every mailbox it is moved to. Gives those.
    pub(super) fn check_omissions(&self, seed: u64) -> BTreeSet<(AccountId, MailPosition)> {
        let mut left_out: BTreeMap<(AccountId, MailPosition), usize> = BTreeMap::new();
        for read in &self.reads {
            for message in read.view.iter().filter(|m| m.is_in(&read.source)) {
                let position = message.row().position();
                let mut given = self.given.iter().filter(|row| row.turn <= read.turn);
                let is_given =
                    given.any(|row| row.account == read.source.account && row.position == position);
                if !read.passed(&position) || is_given {
                    continue;
                }
                let what = format!("seed {seed}: {position:?} of {:?}", read.source);
                assert!(self.flagged.contains(&read.turn), "{what}");
                let lacked = self.reads.iter().any(|earlier| {
                    earlier.turn < read.turn
                        && message.is_in(&earlier.source)
                        && earlier.passed(&position)
                        && !earlier.had(&position, &earlier.source)
                });
                let message = (read.source.account.clone(), position);
                let first = *left_out.entry(message).or_insert(read.turn);
                assert!(lacked || first < read.turn, "{what}");
            }
        }
        left_out.into_keys().collect()
    }
}
