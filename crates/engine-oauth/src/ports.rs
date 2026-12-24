//! What a host provides for keeping a grant: a place for one record, a guard over refreshing it, a
//! hold against suspension, and somewhere to report to.
//!
//! The promises here are what the library's own rest on. A record that can be half written, or a
//! guard that outlives its process, loses a sign-in no code in this crate can save.

use std::{sync::Arc, time::Duration};

use async_trait::async_trait;

use crate::{Clock, GrantedScopes, IssuerError, SystemClock};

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
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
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
    /// `decide` is borrowed, so a store whose calls block cannot take it to another thread. It
    /// reads there, asks `decide` here, and writes there on the condition that the bytes are still
    /// the ones it read, from the start again if they are not. The future may be dropped at any
    /// point, which must do no more than a kill would.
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

/// How long a [`RefreshGuard`] may be held, and so the shortest life a host may give a claim that
/// ends by itself.
///
/// The library holds itself to it by its own clock: it starts no request later than half of this
/// after it was given the guard, and stops storing an answer before the rest is over.
pub const LONGEST_HOLD: Duration = Duration::from_secs(180);

/// The right to refresh a sign-in, one holder at a time among everything that shares the store.
///
/// It is held from before the refresh token is presented until the answer is stored, so a
/// single-use token has one presenter. Only a refresh takes it: changing or erasing a record never
/// waits for a request.
#[async_trait]
pub trait RefreshGuard: Send + Sync + core::fmt::Debug {
    /// Waits for the guard of `id`. Dropping the future gives up the place in the queue.
    ///
    /// It shuts out every other holder, **in this process as well**: two [`Grant`](crate::Grant)s
    /// over one record are two holders. A POSIX record lock (`fcntl`) does not do that, since a
    /// process never conflicts with itself, and closing any descriptor of the file lets go of it;
    /// `flock`, an open file description lock, or a lock of the process beside the file's does.
    ///
    /// It **dies with its process**: a file lock the kernel releases, not a flag in a file.
    /// Machines that share only a database use a claim that the next one waits out, with a life of
    /// at least [`LONGEST_HOLD`]. A claim that ends too soon (a machine that slept) does not lead
    /// to a second presenter by itself: what is about to be presented is recorded only over the
    /// record as it was judged under the guard.
    ///
    /// # Errors
    ///
    /// The guard could not be asked for. Nothing is then presented.
    async fn acquire(&self, id: &GrantId) -> Result<Held, PortError>;
}

/// Asks the operating system not to suspend the process for a while.
pub trait SuspensionHold: Send + Sync + core::fmt::Debug {
    /// Time to work in, or `None` when the system gives none: nothing is then begun.
    ///
    /// It is let go of by dropping it, always after the refresh guard: a system may kill a process
    /// it suspends with a file lock in its hands.
    fn hold(&self) -> Option<Arc<dyn Awake>>;
}

/// Time the operating system has given the process.
#[async_trait]
pub trait Awake: Send + Sync {
    /// How much of it is left, or `None` where there is no limit. No refresh token is presented
    /// with less than ten seconds.
    fn remaining(&self) -> Option<Duration>;

    /// Returns when the time is about to be over (what iOS calls the expiration handler). The
    /// attempt under way is then dropped, the guard with it, and this last: the record says that a
    /// request went out, and the next process to run repeats it. So is the write of an answer that
    /// a store did not take before, which is made again later. Never returns where there is no
    /// limit.
    async fn ending(&self);
}

/// [`SuspensionHold`] on a system that suspends nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct NeverSuspended;

impl SuspensionHold for NeverSuspended {
    fn hold(&self) -> Option<Arc<dyn Awake>> {
        Some(Arc::new(Self))
    }
}

#[async_trait]
impl Awake for NeverSuspended {
    fn remaining(&self) -> Option<Duration> {
        None
    }

    async fn ending(&self) {
        std::future::pending::<()>().await;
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
    Refreshed {
        /// The scopes the issuer says the grant carries now; `None` when it named none, which
        /// means "unchanged". The record has no place for them: a host that shows or acts on them
        /// keeps them in its own document.
        granted: Option<GrantedScopes>,
    },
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
    /// The connection came up and nothing was presented on it: the record could not be written, had
    /// changed, or the time to do it in was over.
    Withheld(String),
    /// The issuer answered and the store did not take it. It is kept and stored later, and what it
    /// was is reported then.
    NotStored(PortError),
    /// The issuer answered and nothing was stored, for the record is no longer the one the answer
    /// is for: the person signed out or in again, or another process has presented the token or
    /// stored an answer since. What it said, the scopes included, says nothing about the sign-in
    /// there is.
    Dropped,
}

/// Where a host hears of every attempt. The library has no logger of its own.
pub trait RefreshObserver: Send + Sync + core::fmt::Debug {
    /// Called after an attempt's result is stored, and when it could not be. It must not wait.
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
