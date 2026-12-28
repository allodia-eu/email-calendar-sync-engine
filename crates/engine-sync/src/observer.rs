//! The streaming sync observer: progress **and** the exact rows that changed.
//!
//! A host driving a streamed sync wants two things after each commit: live
//! "downloaded Y of X" progress, and the specific messages that just landed so it
//! can splice them into its view **without re-querying the whole mailbox**. A
//! [`SyncObserver`] receives both in one [`SyncCommit`], reported after every
//! committed chunk. The commit borrows the just-committed data (zero-copy on the
//! engine side); a host clones only what it keeps.

use engine_core::{
    calendar::Calendar,
    ids::{AccountId, MailboxId, ProviderKey},
    mail::{MailStateChange, Message},
    sync::SyncScope,
};

/// One durable commit the streaming sync just made — progress plus the rows it
/// changed, borrowed for the duration of the callback.
///
/// `upserted`, `patched` and `removed` describe **this commit only** (not the running set), so
/// a host applies them incrementally: insert/update the `upserted` messages, move the flags and
/// the filing of the `patched` ones, splice out the `removed` keys. `fetched`/`total` are the
/// running progress for the pass.
#[derive(Debug)]
#[non_exhaustive]
pub struct SyncCommit<'a> {
    /// The scope this commit belongs to.
    pub scope: &'a SyncScope,
    /// Objects committed (and so host-visible) so far this pass — the running count.
    pub fetched: usize,
    /// The provider's total for the pass, if known (the `X` in "Y of X").
    pub total: Option<usize>,
    /// Messages created or updated in **this** commit — ready to render, no re-read. One the
    /// server gave no arrival for carries the one the store dates it by, or none where the store
    /// could not be asked.
    pub upserted: &'a [Message],
    /// Messages whose flags, categories or filing changed in **this** commit, where the server
    /// reported that and no more: each one's whole new state, on the axes the server spoke for.
    /// Not in `upserted`, as there is no message to render. A message archived elsewhere, or
    /// filed into a folder, can arrive as this alone. The store may hold no such message (it is
    /// older than the window), and shows a change still queued here over the server's.
    pub patched: &'a [MailStateChange],
    /// Keys explicitly removed in **this** commit (a delta's destroyed ids, a
    /// QRESYNC `VANISHED` set) — ready to splice out.
    ///
    /// A [`PassMode::Reconcile`](engine_provider::PassMode) pass tombstones absent
    /// rows by a present-set diff computed inside the store, so those keys are **not**
    /// enumerated here — [`tombstoned`](Self::tombstoned) instead reports *how many*
    /// were removed, and a host reconciles by re-reading the scope. The common
    /// incremental paths (delta, `VANISHED`) do carry their keys here.
    pub removed: &'a [ProviderKey],
    /// Rows removed by this commit that are **not** enumerated in `removed` — the
    /// present-set tombstones of a reconcile pass. `> 0` tells a host a re-snapshot
    /// dropped rows it cannot name individually, so it should re-read the scope; `0`
    /// on every incremental (delta/`VANISHED`) commit, whose removals are in `removed`.
    pub tombstoned: usize,
    /// Whether this commit belongs to a **widening**: mail older than the scope held, fetched
    /// because the window now reaches further back. A host can label such progress as older
    /// mail; [`total`](Self::total) is then the size of what the widening adds.
    pub widening: bool,
}

impl SyncCommit<'_> {
    /// Whether this commit changed nothing a host's view should react to: no upserts, no state
    /// changes, no enumerated removals, and no present-set tombstones.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.changed_keys().next().is_none() && self.tombstoned == 0
    }

    /// Every message this commit names, whatever happened to it: what a host that reads its view
    /// from the store asks about again. The rows counted by `tombstoned` are not among them.
    pub fn changed_keys(&self) -> impl Iterator<Item = &ProviderKey> {
        let whole = self.upserted.iter().map(|message| message.id.key());
        let patched = self.patched.iter().map(|change| &change.key);
        whole.chain(patched).chain(self.removed)
    }
}

/// A sink the streaming sync notifies after each committed chunk.
///
/// Implementations must be cheap and non-blocking (e.g. record into a shared
/// snapshot, push onto a channel); the sync awaits nothing on them. The blanket impl
/// over `Fn(&SyncCommit)` lets a caller pass a closure directly, and composes: a host
/// closure can update its list *and* fold into an
/// [`AccountProgress`](crate::AccountProgress) in one place.
pub trait SyncObserver: Send + Sync {
    /// Receives one durable commit for a scope.
    fn committed(&self, commit: &SyncCommit<'_>);

    /// One account's mail pass has begun, and will sync `folders` of them. `inbox` is the
    /// account's Inbox, when it has one.
    ///
    /// Both arrive only after the folder list has synced, which is why this is reported here
    /// rather than at the call — before it there is no denominator to divide by and no folder
    /// list to find a role in.
    ///
    /// **The Inbox is here because the pass closed the gap a host used to reach through.** The
    /// folder list and the folders were once two calls, so a host could look up the Inbox
    /// between them; one call leaves nowhere to stand, and a host that files streaming rows by
    /// folder needs the answer *before* those rows arrive, not after the pass. The engine has
    /// already resolved it to order the fan-out, so saying so costs nothing.
    ///
    /// Defaulted to nothing, like the two below: an observer that only splices rows says so by
    /// not implementing them, rather than by writing three empty bodies.
    fn account_sync_started(
        &self,
        _account: &AccountId,
        _folders: usize,
        _inbox: Option<&MailboxId>,
    ) {
    }

    /// One folder of that pass has finished, whether or not it succeeded.
    ///
    /// `synced` is false for a folder that failed **or** was skipped because a concurrent pass
    /// held its scope. A host counting progress wants both — the folder is no longer pending
    /// either way, and a count that only advanced on success would stall at "3 of 10" forever.
    fn folder_sync_finished(&self, _account: &AccountId, _scope: &SyncScope, _synced: bool) {}

    /// The account's pass has ended. Always paired with a start, including on the paths that
    /// stop early, so a host can clear its indicator without a timeout.
    fn account_sync_finished(&self, _account: &AccountId) {}

    /// One account's calendar list has synced and is stored, and its events are about to be
    /// fetched. `calendars` is the list as the store now holds it, the default calendar first,
    /// so a host can draw the account's calendars now rather than when every event is in.
    ///
    /// Reported once per [`sync_calendar`](crate::sync_calendar), and only when the list was
    /// fetched and stored: a list that fails ends the call with its error instead.
    fn calendar_list_synced(&self, _account: &AccountId, _calendars: &[Calendar]) {}
}

impl<F: Fn(&SyncCommit<'_>) + Send + Sync> SyncObserver for F {
    fn committed(&self, commit: &SyncCommit<'_>) {
        self(commit);
    }
}

/// A [`SyncObserver`] that ignores every commit — for a sync whose caller does not
/// need progress or change events (e.g. a background reconcile).
#[derive(Debug, Clone, Copy, Default)]
pub struct IgnoreCommits;

impl SyncObserver for IgnoreCommits {
    fn committed(&self, _commit: &SyncCommit<'_>) {}
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use engine_core::{
        ids::{MailboxId, MessageId},
        mail::Message,
        membership::Memberships,
        sync::{JmapDataType, SyncScope},
    };

    use super::*;

    fn account() -> engine_core::ids::AccountId {
        engine_core::ids::AccountId::try_from("acct-1").unwrap()
    }

    fn message(id: &str) -> Message {
        Message::new(
            MessageId::try_from(id).unwrap(),
            Memberships::of_one(MailboxId::try_from("a").unwrap()),
        )
    }

    #[test]
    fn closure_observer_receives_upserts_and_removals() {
        let scope = SyncScope::JmapType {
            account: account(),
            data_type: JmapDataType::Email,
        };
        let seen: Mutex<Vec<(usize, usize, usize)>> = Mutex::new(Vec::new());
        let observer = |c: &SyncCommit<'_>| {
            seen.lock()
                .unwrap()
                .push((c.fetched, c.upserted.len(), c.removed.len()));
        };
        let upserted = vec![message("m1"), message("m2")];
        let removed = vec![ProviderKey::new("gone").unwrap()];
        observer.committed(&SyncCommit {
            scope: &scope,
            fetched: 2,
            total: Some(5),
            upserted: &upserted,
            patched: &[],
            removed: &removed,
            tombstoned: 0,
            widening: false,
        });
        assert_eq!(*seen.lock().unwrap(), vec![(2, 2, 1)]);
    }

    #[test]
    fn empty_commit_is_flagged() {
        let scope = SyncScope::JmapType {
            account: account(),
            data_type: JmapDataType::Email,
        };
        let commit = SyncCommit {
            scope: &scope,
            fetched: 0,
            total: None,
            upserted: &[],
            patched: &[],
            removed: &[],
            tombstoned: 0,
            widening: false,
        };
        assert!(commit.is_empty());
        IgnoreCommits.committed(&commit);
    }
}
