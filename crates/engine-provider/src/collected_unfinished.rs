//! What a pass that did not reach its end hands on.

use engine_core::{
    ids::ProviderKey,
    mail::{MailStateChange, Message},
};

use crate::{Checkpoint, FeedChanges, ListedAfter};

/// What an unfinished pass delivered. The checkpoint to resume from lies behind all of it, so it
/// is recorded before resuming. Each entry was true of the server when it was read; nothing
/// follows from an entry's absence, and after [`Stopped::Listed`] a later pass may not make up for
/// it.
#[derive(Debug, Clone, PartialEq)]
pub struct Seen<T = Message>(FeedChanges<T>);

impl<T> Seen<T> {
    /// Messages seen created or replaced.
    #[must_use]
    pub fn messages(&self) -> &[T] {
        &self.0.changed
    }

    /// Changes of keywords, labels or filing seen, each with the whole resulting state.
    #[must_use]
    pub fn state_changes(&self) -> &[MailStateChange] {
        &self.0.patched
    }

    /// Keys seen destroyed.
    #[must_use]
    pub fn destroyed(&self) -> &[ProviderKey] {
        &self.0.removed
    }

    /// Messages listed whose answer could not be read ([`FeedChanges::unreadable`]).
    #[must_use]
    pub fn unreadable(&self) -> &[ProviderKey] {
        &self.0.unreadable
    }

    /// Messages the server holds and gave no content for ([`FeedChanges::withheld`]).
    #[must_use]
    pub fn withheld(&self) -> &[ProviderKey] {
        &self.0.withheld
    }

    /// All of it, by value.
    #[must_use]
    pub fn into_parts(self) -> SeenParts<T> {
        SeenParts {
            messages: self.0.changed,
            state_changes: self.0.patched,
            destroyed: self.0.removed,
            unreadable: self.0.unreadable,
            withheld: self.0.withheld,
        }
    }
}

/// [`Seen`] by value.
#[derive(Debug, Clone, PartialEq)]
pub struct SeenParts<T = Message> {
    /// [`Seen::messages`].
    pub messages: Vec<T>,
    /// [`Seen::state_changes`].
    pub state_changes: Vec<MailStateChange>,
    /// [`Seen::destroyed`].
    pub destroyed: Vec<ProviderKey>,
    /// [`Seen::unreadable`].
    pub unreadable: Vec<ProviderKey>,
    /// [`Seen::withheld`].
    pub withheld: Vec<ProviderKey>,
}

/// Why a pass did not finish.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stopped {
    /// The delta stopped before the server's changes did.
    CutShort,
    /// The feed cannot prove where its deltas end.
    Unproven,
    /// The delta reached the end of the server's answer, and the server documents that its answers
    /// may lag behind what it has accepted ([`FeedGuarantee::MayLag`](crate::FeedGuarantee)). What
    /// arrived can be handed on and the rest comes with a later pass; nothing follows from what is
    /// missing.
    MayLag,
    /// The feed listed the scope instead of its changes, and cannot prove the listing whole
    /// ([`PassOutcome::Listed`](crate::PassOutcome::Listed)). The listing may have begun in an
    /// unfinished pass this one resumes.
    ///
    /// A host records what it saw and resumes, like after any unfinished pass, and deletes nothing
    /// for being absent from it. After [`ListedAfter::NoCheckpoint`], a host whose copy was empty
    /// when the listing began lost nothing. After [`ListedAfter::LostCheckpoint`], or over a copy
    /// that held messages, what the server destroyed between the host's last checkpoint and the
    /// start of the listing is in neither [`Seen::destroyed`] nor any later pass: the host notes
    /// that its copy may hold messages the server no longer has, and lets nothing rest on their
    /// presence. That lasts until a [`Finished`](super::Finished) covers
    /// [everything](super::Coverage::Everything).
    Listed(ListedAfter),
    /// The stream ended or failed without an outcome, after a checkpoint.
    Interrupted,
}

/// A pass that did not reach its end.
#[derive(Debug, Clone, PartialEq)]
pub struct Unfinished<T = Message> {
    seen: Seen<T>,
    resume: Checkpoint,
    why: Stopped,
}

impl<T> Unfinished<T> {
    pub(super) fn new(seen: FeedChanges<T>, resume: Checkpoint, why: Stopped) -> Self {
        Self {
            seen: Seen(seen),
            resume,
            why,
        }
    }

    /// What arrived.
    #[must_use]
    pub fn seen(&self) -> &Seen<T> {
        &self.seen
    }

    /// Where to resume.
    #[must_use]
    pub fn resume(&self) -> &Checkpoint {
        &self.resume
    }

    /// Why it stopped.
    #[must_use]
    pub fn why(&self) -> Stopped {
        self.why
    }

    /// What arrived, by value.
    #[must_use]
    pub fn into_seen(self) -> Seen<T> {
        self.seen
    }
}
