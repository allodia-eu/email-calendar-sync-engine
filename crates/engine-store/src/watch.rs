//! Telling a host which stored messages a write changed.
//!
//! A store reports from below its own writers: it watches the rows a message is read from and not
//! the calls that change them, so a write added later is reported without a line of its own. This
//! module holds what every store shares: what is told ([`MailChanged`]), the bounded log of one
//! write ([`MailChangeLog`]) and the watchers ([`MailWatchers`]).

use core::fmt;
use std::{
    collections::{BTreeMap, BTreeSet},
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, Mutex, PoisonError},
};

use engine_core::ids::{AccountId, ProviderKey};

/// How many messages of one account a write names; past it, it says [`ChangedMessages::All`].
///
/// Asking about this many costs about what reading the pages shown again does, and the bound keeps
/// a first sync of any size from holding its keys in memory.
pub const MAX_NAMED_MESSAGES: usize = 2_000;

/// The stored messages of one account that one committed write changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailChanged {
    /// The account.
    pub account: AccountId,
    /// Which of its messages.
    pub messages: ChangedMessages,
}

/// Which messages of an account changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangedMessages {
    /// These, stored, changed or removed, each once.
    Keys(Vec<ProviderKey>),
    /// More than [`MAX_NAMED_MESSAGES`]: any message of the account, in any folder.
    All,
}

/// What [`Store::watch_mail`](crate::Store::watch_mail) calls with each change.
pub type MailWatcher = Arc<dyn Fn(&MailChanged) + Send + Sync>;

/// The messages changed so far, by account, in memory bounded by [`MAX_NAMED_MESSAGES`] each.
#[derive(Debug, Default)]
pub struct MailChangeLog {
    /// `None` once an account's messages are no longer named.
    accounts: BTreeMap<AccountId, Option<BTreeSet<ProviderKey>>>,
}

impl MailChangeLog {
    /// Records that `account`'s message `key` changed.
    pub fn note(&mut self, account: &AccountId, key: &str) {
        if !self.accounts.contains_key(account) {
            let none = Some(BTreeSet::new());
            self.accounts.insert(account.clone(), none);
        }
        let Some(Some(named)) = self.accounts.get_mut(account) else {
            return;
        };
        let counted = ProviderKey::new(key).is_ok_and(|key| {
            named.insert(key);
            named.len() <= MAX_NAMED_MESSAGES
        });
        if !counted {
            self.accounts.insert(account.clone(), None);
        }
    }

    /// Moves everything `other` recorded into this log.
    pub fn absorb(&mut self, other: &mut Self) {
        for (account, keys) in core::mem::take(&mut other.accounts) {
            let Some(keys) = keys else {
                self.accounts.insert(account, None);
                continue;
            };
            for key in keys {
                self.note(&account, key.as_str());
            }
        }
    }

    /// Forgets everything recorded.
    pub fn clear(&mut self) {
        self.accounts.clear();
    }

    /// Empties the log into what the watchers are told, one entry an account.
    pub fn take(&mut self) -> Vec<MailChanged> {
        core::mem::take(&mut self.accounts)
            .into_iter()
            .map(|(account, keys)| MailChanged {
                account,
                messages: keys.map_or(ChangedMessages::All, |keys| {
                    ChangedMessages::Keys(keys.into_iter().collect())
                }),
            })
            .collect()
    }
}

/// The watchers of one store, for as long as it is open.
#[derive(Default)]
pub struct MailWatchers {
    watchers: Mutex<Vec<MailWatcher>>,
}

impl fmt::Debug for MailWatchers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MailWatchers").finish_non_exhaustive()
    }
}

impl MailWatchers {
    /// Adds `watcher` beside those there are.
    pub fn add(&self, watcher: MailWatcher) {
        self.lock().push(watcher);
    }

    /// Whether nobody watches.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }

    /// Tells every watcher each of `changes`. The write is committed by now, so a watcher that
    /// panics is passed over: neither the write nor the other watchers fail for it.
    pub fn tell(&self, changes: &[MailChanged]) {
        if changes.is_empty() {
            return;
        }
        // Called on a copy, so a watcher may add another.
        let watchers = self.lock().clone();
        for change in changes {
            for watcher in &watchers {
                drop(catch_unwind(AssertUnwindSafe(|| watcher(change))));
            }
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<MailWatcher>> {
        self.watchers.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
