//! The streaming sync observer: a pass's progress, and the messages it brought.
//!
//! A host driving a streamed sync wants two things after each commit: live
//! "downloaded Y of X" progress, and the messages that just landed, to announce new mail. A
//! [`SyncObserver`] receives both in one [`SyncCommit`], reported after every
//! committed chunk. The commit borrows the just-committed data (zero-copy on the
//! engine side); a host clones only what it keeps.
//!
//! It does not say everything that changed: a view of the stored mail follows
//! [`Store::watch_mail`](engine_store::Store::watch_mail), which reports every write.

use engine_core::{
    calendar::Calendar,
    ids::{AccountId, MailboxId},
    mail::Message,
    sync::SyncScope,
};

/// One durable commit the streaming sync just made: progress plus the messages it
/// brought, borrowed for the duration of the callback.
///
/// `upserted` describes **this commit only** (not the running set). `fetched`/`total` are the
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
    /// Messages created or updated in **this** commit, whole. One the
    /// server gave no arrival for carries the one the store dates it by, or none where the store
    /// could not be asked.
    pub upserted: &'a [Message],
    /// Whether this commit belongs to a **widening**: mail older than the scope held, fetched
    /// because the window now reaches further back. A host can label such progress as older
    /// mail; [`total`](Self::total) is then the size of what the widening adds.
    pub widening: bool,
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
    fn closure_observer_receives_upserts() {
        let scope = SyncScope::JmapType {
            account: account(),
            data_type: JmapDataType::Email,
        };
        let seen: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());
        let observer = |c: &SyncCommit<'_>| {
            seen.lock().unwrap().push((c.fetched, c.upserted.len()));
        };
        let upserted = vec![message("m1"), message("m2")];
        observer.committed(&SyncCommit {
            scope: &scope,
            fetched: 2,
            total: Some(5),
            upserted: &upserted,
            widening: false,
        });
        assert_eq!(*seen.lock().unwrap(), vec![(2, 2)]);
    }
}
