//! A feed pass that ends explicitly: changes, checkpoints, and a terminal outcome the caller must
//! handle. A bare end of the underlying stream is never a success: [`FeedPass::next`] answers it
//! as [`PassFailure::Interrupted`].

use core::{fmt, pin::Pin};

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

/// One slice of a pass's changes, or all of them
/// ([`NetChanges`](crate::NetChanges)), each message as it last was. `T` is what a reader keeps of
/// a message ([`Collected::read_reduced`](crate::Collected::read_reduced)); a feed sends it whole.
#[derive(Debug, Clone, PartialEq)]
pub struct FeedChanges<T = Message> {
    /// Messages created or replaced.
    pub changed: Vec<T>,
    /// Changes of keywords, labels or filing to messages the reader already has, or that
    /// [`changed`](Self::changed) lists: each carries the whole resulting state.
    pub patched: Vec<MailStateChange>,
    /// Keys the server destroyed (a delta's).
    pub removed: Vec<ProviderKey>,
    /// A snapshot's share of the scope's present set.
    pub present: Vec<ProviderKey>,
    /// Messages the server listed here, new or changed, whose answer could not be read. The server
    /// holds them, so a reader deletes nothing for this: it keeps what it has of them, which may
    /// be old, and records that they are missing or out of date. No later pass names them unless
    /// they change again or the scope is listed anew.
    pub unreadable: Vec<ProviderKey>,
    /// Messages the server holds and gave no content for, though it was asked for them. A reader
    /// treats them as it does the [`unreadable`](Self::unreadable) ones; what differs is the
    /// fault, which here is the server's.
    pub withheld: Vec<ProviderKey>,
    /// How many messages the pass expects to list, as the adapter last knew it: what a progress
    /// display divides by. `None` where the adapter cannot tell, as for most deltas. It is a
    /// count of the server's, which may be wrong, so nothing is decided from it.
    pub total: Option<usize>,
}

impl Default for FeedChanges {
    fn default() -> Self {
        Self {
            changed: Vec::new(),
            patched: Vec::new(),
            removed: Vec::new(),
            present: Vec::new(),
            unreadable: Vec::new(),
            withheld: Vec::new(),
            total: None,
        }
    }
}

impl<T> FeedChanges<T> {
    /// Whether it names no message. A [`total`](Self::total) alone is no change.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.changed.is_empty()
            && self.patched.is_empty()
            && self.removed.is_empty()
            && self.present.is_empty()
            && self.unreadable.is_empty()
            && self.withheld.is_empty()
    }
}

impl FeedChanges {
    /// Splits these changes into items of at most `size` messages (`0`: one item). Keys ride on
    /// the first; [`patched`](Self::patched) rides on the last, behind every message it may name;
    /// the total rides on every one.
    #[must_use]
    pub fn split(mut self, size: usize) -> Vec<Self> {
        if size == 0 || self.changed.len() <= size {
            return vec![self];
        }
        let mut rest = self.changed.split_off(size);
        let patched = core::mem::take(&mut self.patched);
        let total = self.total;
        let mut items = vec![self];
        while !rest.is_empty() {
            let after = rest.split_off(size.min(rest.len()));
            items.push(Self {
                changed: rest,
                total,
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
    /// A listing instead of a delta, or the end of one, that may lack a message or change from
    /// before it began. Its keys are no present set, so nothing is deleted by them. The outcome
    /// alone carries the checkpoint, so none is stored without that fact.
    Listed {
        /// Where to resume.
        at: Checkpoint,
        /// What it followed, and so whether destroys were lost.
        after: ListedAfter,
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
        /// The coverage the present set is complete for: the window the pass was asked for, as it
        /// was asked. A reader refuses any other.
        window: MailboxWindows,
        /// Whether a baseline was given, and this lists everything instead of a delta from it.
        fell_back: bool,
    },
}

/// What a listing that cannot prove itself whole followed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListedAfter {
    /// No checkpoint: the scope was listed for the first time. A reader that held none of its
    /// messages then lost nothing. One that did (it dropped its checkpoint, to widen a window for
    /// example) knows so itself, and is in the case below.
    NoCheckpoint,
    /// A checkpoint the feed could not continue from. No pass reports what the server destroyed
    /// between that checkpoint and the start of the listing, so the reader may from here on hold
    /// messages the server no longer has.
    LostCheckpoint,
}

impl PassOutcome {
    /// The checkpoint to persist.
    #[must_use]
    pub fn checkpoint(&self) -> &Checkpoint {
        match self {
            Self::Progress { at } | Self::Listed { at, .. } | Self::CutShort { at } => at,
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

    /// The last checkpoint delivered, if any: where to resume when the pass fails.
    #[must_use]
    pub fn last(&self) -> Option<&Checkpoint> {
        self.last.as_ref()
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
