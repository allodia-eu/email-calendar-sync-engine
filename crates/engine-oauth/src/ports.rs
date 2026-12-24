//! What a host provides for keeping a grant: a place for one record, a guard over refreshing it, a
//! hold against suspension, and somewhere to report to.
//!
//! The promises here are what the library's own rest on. A record that can be half written, or a
//! guard that outlives its process, loses a sign-in no code in this crate can save.

use std::sync::Arc;

use async_trait::async_trait;

use crate::{Clock, IssuerError, SystemClock};

/// Which stored sign-in: the host's own name for it.
///
/// `Debug` hides the value, which may hold an address.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct GrantId(String);

impl GrantId {
    /// The sign-in the host calls `id`.
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// The host's name for it.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl core::fmt::Debug for GrantId {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("GrantId(..)")
    }
}

/// Something a host's port failed at. The message goes to logs, so it holds nothing of a record.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{0}")]
pub struct PortError(Arc<str>);

impl PortError {
    /// A failure described by `message`.
    pub fn new(message: impl core::fmt::Display) -> Self {
        Self(message.to_string().into())
    }
}

/// What to do with a stored record, once it has been seen.
#[derive(Clone, PartialEq, Eq)]
pub enum Change {
    /// Store these bytes in its place, whole.
    Write(Vec<u8>),
    /// Leave it as it is.
    Keep,
}

impl core::fmt::Debug for Change {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::Write(_) => "Write(..)",
            Self::Keep => "Keep",
        })
    }
}

/// Decides a [`Change`] from the bytes stored now, `None` where there are none.
pub type Decide<'a> = dyn for<'b> Fn(Option<&'b [u8]>) -> Change + Send + Sync + 'a;

/// Secure storage of one record per sign-in. The store does not interpret the bytes, and never logs
/// them.
///
/// **Atomic** means: after the process is killed at any point inside an operation,
/// [`read`](Self::read) gives the whole record from before it or the whole record from after it.
/// Never a mixture, an error, or an earlier record.
#[async_trait]
pub trait GrantStore: Send + Sync + core::fmt::Debug {
    /// The record of `id`, or `None` when there is none.
    ///
    /// # Errors
    ///
    /// The store could not be asked, or what it holds is damaged. **Never reported as `None`**: a
    /// locked keychain is not a signed-out person.
    async fn read(&self, id: &GrantId) -> Result<Option<Vec<u8>>, PortError>;

    /// Calls `decide` with the record of `id` and does what it answers, as one atomic step against
    /// every thread and process that shares the store. Once this returns `Ok`, every later `read`,
    /// in any process, gives what was written.
    ///
    /// `decide` is quick and does no I/O. It may be called more than once, for a store that writes
    /// on the condition that what it read is still there; the last answer is the one that counts.
    /// Nothing waits for a network while the store is locked for this.
    ///
    /// # Errors
    ///
    /// The record is the whole old one or the whole new one; the caller reads before it decides
    /// anything.
    async fn replace(&self, id: &GrantId, decide: &Decide<'_>) -> Result<(), PortError>;

    /// Removes the record of `id`. Removing what is absent is a success.
    ///
    /// # Errors
    ///
    /// The record is whole, or gone.
    async fn erase(&self, id: &GrantId) -> Result<(), PortError>;
}

/// Something held until this is dropped.
pub struct Held(Option<Box<dyn Send + Sync>>);

impl Held {
    /// Holds `guard`, whose own `Drop` lets go.
    pub fn new(guard: impl Send + Sync + 'static) -> Self {
        Self(Some(Box::new(guard)))
    }

    /// Nothing held.
    pub const fn nothing() -> Self {
        Self(None)
    }
}

impl core::fmt::Debug for Held {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(if self.0.is_some() { "Held" } else { "Nothing" })
    }
}

/// The right to refresh a sign-in, one holder at a time among everything that shares the store.
///
/// It is held from before the refresh token is presented until the answer is stored, so a
/// single-use token has one presenter. Only a refresh takes it: changing or erasing a record never
/// waits for a request.
#[async_trait]
pub trait RefreshGuard: Send + Sync + core::fmt::Debug {
    /// Waits for the guard of `id`. Dropping the future gives up the place in the queue.
    ///
    /// The guard **dies with its process**: a file lock the kernel releases, or for machines that
    /// share only a database a claim the next one waits out. A process that is the only one to
    /// use a store may hold a lock of its own.
    ///
    /// # Errors
    ///
    /// The guard could not be asked for. Nothing is then presented.
    async fn acquire(&self, id: &GrantId) -> Result<Held, PortError>;
}

/// Keeps the operating system from suspending the process while something is held.
pub trait SuspensionHold: Send + Sync + core::fmt::Debug {
    /// Asks for time until the answer is dropped. Best effort: a process suspended anyway is one
    /// that was killed, as far as the record is concerned.
    fn hold(&self) -> Held;
}

/// [`SuspensionHold`] on a system that suspends nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct NeverSuspended;

impl SuspensionHold for NeverSuspended {
    fn hold(&self) -> Held {
        Held::nothing()
    }
}

/// One attempt to refresh, for a host's log.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct RefreshEvent {
    /// Which sign-in.
    pub grant: GrantId,
    /// How often its refresh token had been presented before this without an answer. What becomes
    /// of an attempt after one shows whether the issuer forgives a repeat.
    pub unanswered_before: u64,
    /// What became of this attempt.
    pub result: AttemptResult,
    /// Whether a person is now to be asked to sign in again.
    pub asks_to_sign_in: bool,
}

/// What became of one attempt to refresh.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum AttemptResult {
    /// The grant works: a new access token is stored.
    Refreshed,
    /// The issuer refused the grant.
    Refused(IssuerError),
    /// The issuer takes no requests for now (`429`, `503`).
    Throttled,
    /// The issuer answered with an error that is not about the grant.
    Declined(IssuerError),
    /// No readable answer came, and the request may have been processed.
    NoAnswer(String),
    /// The connection did not come up, so nothing was presented.
    Unreachable(String),
}

/// Where a host hears of every attempt. The library has no logger of its own.
pub trait RefreshObserver: Send + Sync + core::fmt::Debug {
    /// Called once per attempt, after its result is stored.
    fn observed(&self, event: &RefreshEvent);
}

/// Everything a host provides, shared by all its grants.
#[derive(Debug, Clone)]
pub struct Ports {
    pub(crate) store: Arc<dyn GrantStore>,
    pub(crate) guard: Arc<dyn RefreshGuard>,
    pub(crate) suspension: Arc<dyn SuspensionHold>,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) observer: Option<Arc<dyn RefreshObserver>>,
}

impl Ports {
    /// The two every host has to provide: the store, and the guard over it.
    pub fn new(store: Arc<dyn GrantStore>, guard: Arc<dyn RefreshGuard>) -> Self {
        Self {
            store,
            guard,
            suspension: Arc::new(NeverSuspended),
            clock: Arc::new(SystemClock),
            observer: None,
        }
    }

    /// Holds off suspension with `suspension`: needed on every system that suspends a process.
    #[must_use]
    pub fn with_suspension_hold(mut self, suspension: Arc<dyn SuspensionHold>) -> Self {
        self.suspension = suspension;
        self
    }

    /// Reads the time from `clock`.
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// Reports every attempt to `observer`.
    #[must_use]
    pub fn with_observer(mut self, observer: Arc<dyn RefreshObserver>) -> Self {
        self.observer = Some(observer);
        self
    }
}
