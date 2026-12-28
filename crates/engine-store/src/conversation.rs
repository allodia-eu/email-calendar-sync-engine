//! A folder's list drawn as conversations: which of them stand on a page, and what became of the
//! ones some messages are in.
//!
//! Written once, over the backend's own [`list_mail`](crate::StoreRead::list_mail), so that every
//! backend agrees on where a conversation stands. A backend runs it over one state of its data.

use std::collections::BTreeSet;

use engine_core::ids::{AccountId, MailboxId, ProviderKey, ThreadId};

use crate::{
    error::Result,
    place::{MailListRow, MailPlace},
    read::MailSelector,
};

/// A conversation as it stands in a folder's list, or a unified inbox's.
///
/// Conversations are an account's own. A message that has no thread is one by itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailConversation {
    /// The place of its newest message **filed in the folders listed**, which is where the
    /// conversation stands, whatever newer message it has elsewhere (a reply in Sent).
    pub place: MailPlace,
    /// Every message of it the store holds, in any folder, newest first. As in every read of a
    /// thread, a message held in two scopes while it moves is here twice, under one key.
    pub members: Vec<MailListRow>,
}

/// One page of a folder's conversations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationPage {
    /// The conversations, newest place first.
    pub conversations: Vec<MailConversation>,
    /// Whether the store holds more of them below the last one.
    pub more: bool,
}

/// What became of the conversations that some messages were in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationChanges {
    /// The conversations in the folders that hold any of the messages asked about, newest place
    /// first.
    pub current: Vec<MailConversation>,
    /// The messages asked about that are in none of them: no longer stored, or in a conversation
    /// with nothing left in the folders.
    pub gone: Vec<ProviderKey>,
}

/// The fewest and the most rows read at once while looking for the next conversations.
const ROWS_AT_ONCE: (usize, usize) = (32, 256);

/// Reads the conversations of the list `mailboxes` make, out of `list_mail`, the backend's
/// [`list_mail`](crate::StoreRead::list_mail) over one state of its data.
#[derive(Debug)]
pub struct ConversationReader<'a, R> {
    mailboxes: &'a [(AccountId, MailboxId)],
    list_mail: R,
}

impl<'a, R> ConversationReader<'a, R>
where
    R: Fn(&[AccountId], MailSelector<'_>, usize) -> Result<Vec<MailListRow>>,
{
    /// A reader of the conversations in `mailboxes`.
    pub fn new(mailboxes: &'a [(AccountId, MailboxId)], list_mail: R) -> Self {
        Self {
            mailboxes,
            list_mail,
        }
    }

    /// The first `limit` conversations that stand below `after`.
    ///
    /// Walks the messages below `after`, newest first. The first one met of a conversation is where
    /// it stands, unless it has one above `after`: then it belongs to an earlier page.
    ///
    /// # Errors
    ///
    /// Returns what `list_mail` fails with.
    pub fn page(&self, after: Option<&MailPlace>, limit: usize) -> Result<ConversationPage> {
        let accounts: BTreeSet<&AccountId> =
            self.mailboxes.iter().map(|(owner, _)| owner).collect();
        let accounts: Vec<AccountId> = accounts.into_iter().cloned().collect();
        let at_once = limit
            .saturating_add(1)
            .clamp(ROWS_AT_ONCE.0, ROWS_AT_ONCE.1);
        let mut met = BTreeSet::new();
        let mut conversations = Vec::new();
        let mut below = after.cloned();
        loop {
            let select = MailSelector::FiledIn(self.mailboxes, below.as_ref());
            let rows = (self.list_mail)(&accounts, select, at_once)?;
            for row in &rows {
                if !met.insert(conversation_of(row)) {
                    continue;
                }
                let found = self.complete(row)?;
                let Some(found) = found.filter(|it| after.is_none_or(|after| it.place < *after))
                else {
                    continue;
                };
                if conversations.len() == limit {
                    return Ok(ConversationPage {
                        conversations,
                        more: true,
                    });
                }
                conversations.push(found);
            }
            if rows.len() < at_once {
                return Ok(ConversationPage {
                    conversations,
                    more: false,
                });
            }
            below = rows.last().map(MailListRow::place);
        }
    }

    /// The conversations that `keys`, messages of `account`, are in, and the keys in none.
    ///
    /// # Errors
    ///
    /// Returns what `list_mail` fails with.
    pub fn of_keys(
        &self,
        account: &AccountId,
        keys: &[ProviderKey],
    ) -> Result<ConversationChanges> {
        let of = core::slice::from_ref(account);
        let mut met = BTreeSet::new();
        let mut current = Vec::new();
        for row in (self.list_mail)(of, MailSelector::Keys(keys), usize::MAX)? {
            if met.insert(conversation_of(&row)) {
                current.extend(self.complete(&row)?);
            }
        }
        current.sort_by(|a, b| b.place.cmp(&a.place));
        let members = current.iter().flat_map(|found| &found.members);
        let held: BTreeSet<&ProviderKey> = members.map(|row| &row.mail.key).collect();
        let gone = keys.iter().filter(|key| !held.contains(key)).cloned();
        Ok(ConversationChanges {
            gone: gone.collect(),
            current,
        })
    }

    /// The whole conversation `row` is in, or `None` when none of it is in the folders.
    fn complete(&self, row: &MailListRow) -> Result<Option<MailConversation>> {
        let select = match &row.mail.thread_id {
            Some(thread) => MailSelector::Threads(core::slice::from_ref(thread)),
            None => MailSelector::Keys(core::slice::from_ref(&row.mail.key)),
        };
        let of = core::slice::from_ref(&row.account);
        let members = (self.list_mail)(of, select, usize::MAX)?;
        let filed = members.iter().filter(|member| self.files(member));
        let place = filed.map(MailListRow::place).max();
        Ok(place.map(|place| MailConversation { place, members }))
    }

    fn files(&self, row: &MailListRow) -> bool {
        let mut named = self.mailboxes.iter();
        named.any(|(owner, mailbox)| *owner == row.account && row.mailboxes.contains(mailbox))
    }
}

/// What tells the conversation of `row` from every other: its thread, or itself without one.
fn conversation_of(row: &MailListRow) -> (AccountId, Option<ThreadId>, Option<ProviderKey>) {
    let thread = row.mail.thread_id.clone();
    let alone = thread.is_none().then(|| row.mail.key.clone());
    (row.account.clone(), thread, alone)
}
