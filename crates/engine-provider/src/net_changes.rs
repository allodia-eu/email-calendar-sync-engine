//! The items of one pass, netted.

use std::collections::HashMap;

use engine_core::{
    ids::ProviderKey,
    mail::{MailStateChange, Message},
};

use crate::FeedChanges;

/// What the items of one pass come to, each message as it last was: one destroyed after it was
/// listed is only destroyed, and one listed again is held once.
///
/// A state change after a destroy says that the server holds the message, so the destroy is taken
/// back. The change alone serves only a reader that has the message
/// ([`FeedChanges::patched`]), and one that applies item by item has dropped it. A feed that can
/// meet this order sends the message whole.
///
/// # Examples
///
/// ```
/// use engine_core::ids::ProviderKey;
/// use engine_provider::{FeedChanges, NetChanges};
///
/// let gone = FeedChanges {
///     removed: vec![ProviderKey::new("m1").unwrap()],
///     ..FeedChanges::default()
/// };
/// let mut net = NetChanges::default();
/// net.absorb(gone.clone());
/// net.absorb(gone.clone());
/// assert_eq!(net.into_changes(), gone);
/// ```
#[derive(Debug)]
pub struct NetChanges<T = Message> {
    changed: Latest<T>,
    patched: Latest<MailStateChange>,
    removed: Latest<ProviderKey>,
    present: Vec<ProviderKey>,
    unreadable: Latest<ProviderKey>,
    withheld: Latest<ProviderKey>,
    total: Option<usize>,
}

impl Default for NetChanges {
    fn default() -> Self {
        Self::nothing()
    }
}

impl NetChanges {
    /// Adds what the next item of the pass said.
    pub fn absorb(&mut self, later: FeedChanges) {
        self.absorb_reduced(later, |message| message);
    }
}

impl<T> NetChanges<T> {
    /// A pass that has said nothing yet.
    pub(crate) fn nothing() -> Self {
        Self {
            changed: Latest::default(),
            patched: Latest::default(),
            removed: Latest::default(),
            present: Vec::new(),
            unreadable: Latest::default(),
            withheld: Latest::default(),
            total: None,
        }
    }

    /// Adds what the next item of the pass said, holding what `keep` makes of each message.
    pub(crate) fn absorb_reduced(
        &mut self,
        later: FeedChanges,
        mut keep: impl FnMut(Message) -> T,
    ) {
        for key in later.changed.iter().map(|m| m.id.key()) {
            self.patched.forget(key);
            self.removed.forget(key);
            self.unreadable.forget(key);
            self.withheld.forget(key);
        }
        for key in &later.removed {
            self.changed.forget(key);
            self.patched.forget(key);
            self.unreadable.forget(key);
            self.withheld.forget(key);
        }
        for message in later.changed {
            self.changed.put(message.id.key().clone(), keep(message));
        }
        for change in later.patched {
            self.removed.forget(&change.key);
            self.patched.put(change.key.clone(), change);
        }
        for key in later.removed {
            self.removed.put(key.clone(), key);
        }
        // One read earlier in the pass stays as it was read, and is named here as out of date.
        for key in later.unreadable {
            self.removed.forget(&key);
            self.unreadable.put(key.clone(), key);
        }
        for key in later.withheld {
            self.removed.forget(&key);
            self.withheld.put(key.clone(), key);
        }
        self.present.extend(later.present);
        self.total = later.total.or(self.total);
    }

    /// The whole pass as one set of changes, each entry in the place it was last said.
    #[must_use]
    pub fn into_changes(self) -> FeedChanges<T> {
        FeedChanges {
            changed: self.changed.into_vec(),
            patched: self.patched.into_vec(),
            removed: self.removed.into_vec(),
            present: self.present,
            unreadable: self.unreadable.into_vec(),
            withheld: self.withheld.into_vec(),
            total: self.total,
        }
    }
}

/// Entries in the order they were last said, one per key.
#[derive(Debug)]
struct Latest<T> {
    entries: Vec<Option<T>>,
    at: HashMap<ProviderKey, usize>,
}

impl<T> Default for Latest<T> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            at: HashMap::new(),
        }
    }
}

impl<T> Latest<T> {
    fn forget(&mut self, key: &ProviderKey) {
        if let Some(at) = self.at.remove(key) {
            self.entries[at] = None;
        }
    }

    fn put(&mut self, key: ProviderKey, entry: T) {
        if let Some(before) = self.at.insert(key, self.entries.len()) {
            self.entries[before] = None;
        }
        self.entries.push(Some(entry));
    }

    fn into_vec(self) -> Vec<T> {
        self.entries.into_iter().flatten().collect()
    }
}
