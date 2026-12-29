//! A folder's list, or a unified inbox's, as a host draws it: which entries stand on a page, and
//! what became of the ones some messages are in.
//!
//! Written once, over the reads a backend already has ([`MailListSource`]), so that every backend
//! agrees on where an entry stands and on what the queue hides. A backend runs it over one state
//! of its data.

use std::collections::{BTreeMap, BTreeSet};

use engine_core::{
    ids::{AccountId, MailboxId, ProviderKey, ThreadId},
    sync::{ObjectKind, SyncScope},
};
use engine_provider::FilingRules;
use serde_json::Value;

use crate::{
    error::{Result, StoreError},
    outbox::PendingOpRow,
    place::{MailListRow, MailPlace},
    read::MailSelector,
    removal::Removals,
};

/// What one entry of a list is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MailListGrouping {
    /// One message.
    Messages,
    /// One conversation. Conversations are an account's own, and a message that has no thread is
    /// one by itself.
    Conversations,
}

/// One entry of a folder's list, or a unified inbox's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailListEntry {
    /// The place of its newest message **filed in the folders listed**, which is where the entry
    /// stands, whatever newer message a conversation has elsewhere (a reply in Sent).
    pub place: MailPlace,
    /// In a list of messages, the message. In a list of conversations, every message of it the
    /// store holds, in any folder, newest first, but for those a queued removal takes out of the
    /// folders listed. As in every read of a thread, a message held in two scopes while it moves
    /// is here twice, under one key.
    pub members: Vec<MailListRow>,
}

/// One page of a list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailListPage {
    /// The entries, newest place first.
    pub entries: Vec<MailListEntry>,
    /// Whether the store holds more of them below the last one.
    pub more: bool,
}

/// What became of the entries that some messages were in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailListChanges {
    /// The entries of the list that hold any of the messages asked about, newest place first.
    pub current: Vec<MailListEntry>,
    /// The messages asked about that are in none of them: no longer stored, hidden by a queued
    /// removal, or in an entry with nothing left in the folders.
    pub gone: Vec<ProviderKey>,
}

/// What [`MailListReader`] reads a list from: a backend's own reads, over one state of its data.
pub trait MailListSource {
    /// [`StoreRead::list_mail`](crate::StoreRead::list_mail).
    ///
    /// # Errors
    ///
    /// Returns `StoreError::Backend` on a backend failure.
    fn list_mail(
        &self,
        accounts: &[AccountId],
        select: MailSelector<'_>,
        limit: usize,
    ) -> Result<Vec<MailListRow>>;

    /// [`StoreRead::list_mail_edits`](crate::StoreRead::list_mail_edits).
    ///
    /// # Errors
    ///
    /// Returns `StoreError::Backend` on a backend failure.
    fn list_mail_edits(&self, account: &AccountId) -> Result<Vec<PendingOpRow>>;

    /// [`StoreRead::account_scopes`](crate::StoreRead::account_scopes).
    ///
    /// # Errors
    ///
    /// Returns `StoreError::Backend` on a backend failure.
    fn account_scopes(&self, account: &AccountId) -> Result<Vec<SyncScope>>;

    /// The payloads of [`StoreRead::scope_objects`](crate::StoreRead::scope_objects).
    ///
    /// # Errors
    ///
    /// Returns `StoreError::Backend` on a backend failure.
    fn objects(&self, scope: &SyncScope) -> Result<Vec<Value>>;
}

/// The fewest and the most rows read at once while looking for the next entries.
const ROWS_AT_ONCE: (usize, usize) = (32, 256);

/// Reads the list `mailboxes` make, without what a queued removal takes out of it.
#[derive(Debug)]
pub struct MailListReader<'a, S> {
    source: S,
    mailboxes: &'a [(AccountId, MailboxId)],
    grouping: MailListGrouping,
    /// The queued removals of each account listed.
    removals: BTreeMap<&'a AccountId, Removals>,
}

impl<'a, S: MailListSource> MailListReader<'a, S> {
    /// A reader of the list `mailboxes` make, one entry a `grouping`. Reads the queue.
    ///
    /// # Errors
    ///
    /// Returns what `source` fails with, or [`StoreError::Backend`] for a stored mailbox that does
    /// not decode.
    pub fn new(
        source: S,
        mailboxes: &'a [(AccountId, MailboxId)],
        grouping: MailListGrouping,
    ) -> Result<Self> {
        let mut removals = BTreeMap::new();
        for (account, _) in mailboxes {
            if !removals.contains_key(account) {
                removals.insert(account, removals_of(&source, account)?);
            }
        }
        Ok(Self {
            source,
            mailboxes,
            grouping,
            removals,
        })
    }

    /// The first `limit` entries that stand below `after`.
    ///
    /// Walks the messages below `after`, newest first. An entry is read when the first message of
    /// it is met, and listed when the walk reaches its place. That is a later message where the
    /// first is hidden, and none where it stands above `after`: then it is on an earlier page.
    ///
    /// # Errors
    ///
    /// Returns what the source fails with.
    pub fn page(&self, after: Option<&MailPlace>, limit: usize) -> Result<MailListPage> {
        let accounts: Vec<AccountId> = self.removals.keys().copied().cloned().collect();
        let at_once = limit
            .saturating_add(1)
            .clamp(ROWS_AT_ONCE.0, ROWS_AT_ONCE.1);
        let mut met = BTreeMap::new();
        let mut entries = Vec::new();
        let mut below = after.cloned();
        loop {
            let select = MailSelector::FiledIn(self.mailboxes, below.as_ref());
            let rows = self.source.list_mail(&accounts, select, at_once)?;
            for row in &rows {
                let place = row.place();
                let id = self.entry_id(row);
                if !met.contains_key(&id) {
                    let ahead = self.entry_of(row)?.filter(|entry| entry.place <= place);
                    met.insert(id.clone(), ahead);
                }
                let reached = met
                    .get_mut(&id)
                    .and_then(|ahead| ahead.take_if(|entry| entry.place == place));
                let Some(entry) = reached else {
                    continue;
                };
                if entries.len() == limit {
                    return Ok(MailListPage {
                        entries,
                        more: true,
                    });
                }
                entries.push(entry);
            }
            if rows.len() < at_once {
                return Ok(MailListPage {
                    entries,
                    more: false,
                });
            }
            below = rows.last().map(MailListRow::place);
        }
    }

    /// The entries that `keys`, messages of `account`, are in, and the keys in none.
    ///
    /// # Errors
    ///
    /// Returns what the source fails with.
    pub fn of_keys(&self, account: &AccountId, keys: &[ProviderKey]) -> Result<MailListChanges> {
        let of = core::slice::from_ref(account);
        let mut met = BTreeSet::new();
        let mut current = Vec::new();
        let named = MailSelector::Keys(keys);
        for row in self.source.list_mail(of, named, usize::MAX)? {
            if met.insert(self.entry_id(&row)) {
                current.extend(self.entry_of(&row)?);
            }
        }
        current.sort_by(|a, b| b.place.cmp(&a.place));
        let members = current.iter().flat_map(|entry| &entry.members);
        let held: BTreeSet<&ProviderKey> = members.map(|row| &row.mail.key).collect();
        let gone = keys.iter().filter(|key| !held.contains(key)).cloned();
        Ok(MailListChanges {
            gone: gone.collect(),
            current,
        })
    }

    /// The whole entry `row` is in, or `None` when nothing of it is listed.
    fn entry_of(&self, row: &MailListRow) -> Result<Option<MailListEntry>> {
        let alone = self.grouping == MailListGrouping::Messages;
        // Read again only where it is not listed: another scope may hold a copy that is.
        let mut members = if alone && self.lists(row) {
            vec![row.clone()]
        } else {
            let select = match self.thread_of(row) {
                Some(thread) => MailSelector::Threads(core::slice::from_ref(thread)),
                None => MailSelector::Keys(core::slice::from_ref(&row.mail.key)),
            };
            let of = core::slice::from_ref(&row.account);
            self.source.list_mail(of, select, usize::MAX)?
        };
        let listed = members.iter().filter(|member| self.lists(member));
        let Some(place) = listed.map(MailListRow::place).max() else {
            return Ok(None);
        };
        if alone {
            members.retain(|member| self.lists(member) && member.place() == place);
            members.truncate(1);
        } else {
            members.retain(|member| self.lists(member) || !self.is_taken_out(member));
        }
        Ok(Some(MailListEntry { place, members }))
    }

    /// The thread that makes `row` one entry with others, if any does.
    fn thread_of<'r>(&self, row: &'r MailListRow) -> Option<&'r ThreadId> {
        match self.grouping {
            MailListGrouping::Messages => None,
            MailListGrouping::Conversations => row.mail.thread_id.as_ref(),
        }
    }

    /// What tells the entry of `row` from every other: its thread, or itself without one.
    fn entry_id(&self, row: &MailListRow) -> (AccountId, Option<ThreadId>, Option<ProviderKey>) {
        let thread = self.thread_of(row).cloned();
        let alone = thread.is_none().then(|| row.mail.key.clone());
        (row.account.clone(), thread, alone)
    }

    /// Whether `row` is filed in a folder listed that no queued removal takes it out of.
    fn lists(&self, row: &MailListRow) -> bool {
        self.folders_of(&row.account)
            .any(|folder| row.mailboxes.contains(folder) && !self.hides(row, folder))
    }

    /// Whether a queued removal takes `row` out of a folder listed.
    fn is_taken_out(&self, row: &MailListRow) -> bool {
        self.folders_of(&row.account)
            .any(|folder| self.hides(row, folder))
    }

    fn hides(&self, row: &MailListRow, folder: &MailboxId) -> bool {
        let removals = self.removals.get(&row.account);
        removals.is_some_and(|removals| removals.hide(row, folder))
    }

    fn folders_of(&self, account: &AccountId) -> impl Iterator<Item = &'a MailboxId> {
        let named = self.mailboxes.iter();
        named.filter_map(move |(owner, mailbox)| (owner == account).then_some(mailbox))
    }
}

/// The removals `account` has queued.
fn removals_of(source: &impl MailListSource, account: &AccountId) -> Result<Removals> {
    Removals::read(&source.list_mail_edits(account)?, || {
        let mut rules = FilingRules::default();
        for scope in source.account_scopes(account)? {
            if scope.object_kind() != Some(ObjectKind::Mailbox) {
                continue;
            }
            rules.by_label |= scope.files_by_label();
            for payload in source.objects(&scope)? {
                let mailbox = serde_json::from_value(payload);
                rules
                    .mailboxes
                    .push(mailbox.map_err(|err| StoreError::Backend(err.to_string()))?);
            }
        }
        Ok(rules)
    })
}
