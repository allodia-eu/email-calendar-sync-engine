//! A feed pass that ends explicitly: changes, checkpoints, and a terminal outcome the caller must
//! handle. A bare end of the underlying stream is never a success: [`FeedPass::next`] answers it
//! as [`PassFailure::Interrupted`].

use core::{fmt, pin::Pin};
use std::collections::BTreeSet;

use engine_core::{
    ids::ProviderKey,
    mail::{MailStateChange, Message},
    sync::{MailboxWindows, SyncScope, SyncState},
};
use futures_core::stream::Stream;
use futures_util::StreamExt;

use crate::{ProviderError, SyncKind};

/// The scope a feed's cursor is bound to, and the feed version that wrote it.
///
/// The version stays beside the stored scope, never inside it: the store keys cursors by the
/// [`SyncScope`] alone, so a stored scope stays byte-identical.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedScope {
    scope: SyncScope,
    version: u16,
}

impl FeedScope {
    /// `scope` as written by feed `version`.
    #[must_use]
    pub fn new(scope: SyncScope, version: u16) -> Self {
        Self { scope, version }
    }

    /// The stored scope.
    #[must_use]
    pub fn scope(&self) -> &SyncScope {
        &self.scope
    }

    /// The feed version.
    #[must_use]
    pub fn version(&self) -> u16 {
        self.version
    }
}

/// A point a pass may resume from: a state, bound to the scope and feed version it is valid for.
///
/// Distinct from an interactive page continuation and from an operation receipt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkpoint {
    scope: FeedScope,
    state: SyncState,
}

impl Checkpoint {
    /// `state`, valid for `scope`.
    #[must_use]
    pub fn new(scope: FeedScope, state: SyncState) -> Self {
        Self { scope, state }
    }

    /// The scope it is bound to.
    #[must_use]
    pub fn scope(&self) -> &FeedScope {
        &self.scope
    }

    /// The provider's state.
    #[must_use]
    pub fn state(&self) -> &SyncState {
        &self.state
    }
}

/// One slice of a pass's changes, or all of them, each message as it last was.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FeedChanges {
    /// Messages created or replaced.
    pub changed: Vec<Message>,
    /// Changes of keywords, labels or filing to messages the reader already has, or that
    /// [`changed`](Self::changed) lists: each carries the whole resulting state.
    pub patched: Vec<MailStateChange>,
    /// Keys the server destroyed (a delta's).
    pub removed: Vec<ProviderKey>,
    /// A snapshot's share of the scope's present set.
    pub present: Vec<ProviderKey>,
}

impl FeedChanges {
    /// Adds what a later item of the same pass said, so that each message stands as it last was:
    /// one destroyed after it was listed is only destroyed, and one listed again is held once.
    pub fn absorb(&mut self, later: FeedChanges) {
        let listed: BTreeSet<&ProviderKey> = later.changed.iter().map(|m| m.id.key()).collect();
        let moved: BTreeSet<&ProviderKey> = later.patched.iter().map(|p| &p.key).collect();
        let gone: BTreeSet<&ProviderKey> = later.removed.iter().collect();
        if !listed.is_empty() || !gone.is_empty() {
            self.changed.retain(|m| {
                let key = m.id.key();
                !listed.contains(key) && !gone.contains(key)
            });
        }
        if !(listed.is_empty() && moved.is_empty() && gone.is_empty()) {
            self.patched.retain(|p| {
                !listed.contains(&p.key) && !moved.contains(&p.key) && !gone.contains(&p.key)
            });
        }
        if !listed.is_empty() || !gone.is_empty() {
            self.removed
                .retain(|key| !listed.contains(key) && !gone.contains(key));
        }
        self.changed.extend(later.changed);
        self.patched.extend(later.patched);
        self.removed.extend(later.removed);
        self.present.extend(later.present);
    }

    /// Splits these changes into items of at most `size` messages (`0`: one item). Keys ride on
    /// the first; [`patched`](Self::patched) rides on the last, behind every message it may name.
    #[must_use]
    pub fn split(mut self, size: usize) -> Vec<Self> {
        if size == 0 || self.changed.len() <= size {
            return vec![self];
        }
        let mut rest = self.changed.split_off(size);
        let patched = core::mem::take(&mut self.patched);
        let mut items = vec![self];
        while !rest.is_empty() {
            let after = rest.split_off(size.min(rest.len()));
            items.push(Self {
                changed: rest,
                ..Self::default()
            });
            rest = after;
        }
        if let Some(last) = items.last_mut() {
            last.patched = patched;
        }
        items
    }
}

/// How a pass ended, when it did not fail.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub enum PassOutcome {
    /// Progress through `at`. Persist the work covered and resume; unseen items are unknown.
    /// What a feed that cannot prove its end reports.
    Progress {
        /// Where to resume.
        at: Checkpoint,
    },
    /// A delta that stopped before the server's changes did. Continue from `at`; what was not
    /// seen is unknown.
    CutShort {
        /// Where to continue.
        at: Checkpoint,
    },
    /// A delta exhausted from a known baseline: the changes of the interval `from..to`, all.
    Exhausted {
        /// The baseline the delta ran from.
        from: Checkpoint,
        /// Where it ended.
        to: Checkpoint,
    },
    /// A snapshot complete for the scope within `window`.
    Complete {
        /// The cursor to continue with.
        to: Checkpoint,
        /// The coverage the present set is complete for.
        window: MailboxWindows,
        /// Whether it replaced a delta the server could not calculate.
        fell_back: bool,
    },
}

impl PassOutcome {
    /// The checkpoint to persist.
    #[must_use]
    pub fn checkpoint(&self) -> &Checkpoint {
        match self {
            Self::Progress { at } | Self::CutShort { at } => at,
            Self::Exhausted { to, .. } | Self::Complete { to, .. } => to,
        }
    }
}

/// How a pass failed. Keep prior durable work; nothing is deleted.
#[derive(Debug)]
pub enum PassFailure {
    /// The cursor is not valid for the scope or feed version asked; refused before any I/O.
    InvalidCursor,
    /// The provider failed.
    Failed(ProviderError),
    /// The stream ended without a terminal outcome: incomplete, whatever it delivered.
    Interrupted {
        /// The last checkpoint seen, if any.
        last: Option<Checkpoint>,
    },
}

impl fmt::Display for PassFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidCursor => f.write_str("the cursor is not valid for the scope asked"),
            Self::Failed(error) => write!(f, "the pass failed: {error}"),
            Self::Interrupted { .. } => f.write_str("the pass ended without an outcome"),
        }
    }
}

impl std::error::Error for PassFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Failed(error) => Some(error),
            Self::InvalidCursor | Self::Interrupted { .. } => None,
        }
    }
}

impl From<ProviderError> for PassFailure {
    fn from(error: ProviderError) -> Self {
        Self::Failed(error)
    }
}

/// One step of a pass.
#[derive(Debug, Clone, PartialEq)]
pub enum FeedItem {
    /// Changes of the given kind.
    Changes(SyncKind, FeedChanges),
    /// A point to persist and resume from.
    Checkpoint(Checkpoint),
    /// The terminal outcome; nothing follows it.
    End(PassOutcome),
}

/// The raw stream an adapter produces.
pub type FeedStream<'a> = Pin<Box<dyn Stream<Item = Result<FeedItem, PassFailure>> + Send + 'a>>;

/// A pass as the host drives it: [`next`](Self::next) until [`FeedItem::End`]. A host that decides
/// from what a pass did **not** list reads it through [`Collected`](crate::Collected) instead.
pub struct FeedPass<'a> {
    stream: FeedStream<'a>,
    last: Option<Checkpoint>,
    ended: bool,
}

impl fmt::Debug for FeedPass<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FeedPass")
            .field("last", &self.last)
            .field("ended", &self.ended)
            .finish_non_exhaustive()
    }
}

impl<'a> FeedPass<'a> {
    /// Wraps an adapter's stream.
    #[must_use]
    pub fn new(stream: FeedStream<'a>) -> Self {
        Self {
            stream,
            last: None,
            ended: false,
        }
    }

    /// A pass refused before any I/O.
    #[must_use]
    pub fn refused(failure: PassFailure) -> Self {
        Self::new(Box::pin(futures_util::stream::once(async { Err(failure) })))
    }

    /// The next step.
    ///
    /// # Errors
    ///
    /// The adapter's failure, or [`PassFailure::Interrupted`] when its stream ends without an
    /// outcome or is asked past one.
    pub async fn next(&mut self) -> Result<FeedItem, PassFailure> {
        if self.ended {
            return Err(PassFailure::Interrupted {
                last: self.last.clone(),
            });
        }
        match self.stream.next().await {
            None => {
                self.ended = true;
                Err(PassFailure::Interrupted {
                    last: self.last.clone(),
                })
            }
            Some(Err(failure)) => {
                self.ended = true;
                Err(failure)
            }
            Some(Ok(item)) => {
                match &item {
                    FeedItem::Checkpoint(at) => self.last = Some(at.clone()),
                    FeedItem::End(_) => self.ended = true,
                    FeedItem::Changes(..) => {}
                }
                Ok(item)
            }
        }
    }
}
