//! One stored grant, kept working: who may refresh it, when, and what is stored around it.
//!
//! An attempt runs in this order, and every step is there for a process that dies after it:
//!
//! 1. Hold off suspension, take the refresh guard, and read the record **under** it: another
//!    process may have refreshed while this one waited, and then there is nothing to do.
//! 2. Bring the connection up. A device without a network stops here, with nothing stored.
//! 3. Store that the refresh token is about to go out, if the record is still as it was judged. If
//!    that fails, send nothing.
//! 4. Send, once, and read the answer.
//! 5. Store the answer, if the record is still the one the request was made for. A sign-out or a
//!    new sign-in in the meantime wins, and the answer is dropped. A store that fails is asked
//!    again before the guard is let go of, and after that until it takes the answer.
//! 6. Release the guard, and only then hand the token out.
//!
//! The guard is never held through a wait: what the schedule says is stored, and
//! the caller is told when to come back.

use std::{
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use engine_provider::Secret;
use futures_util::{
    FutureExt,
    future::{BoxFuture, Shared},
};
use tokio::task::JoinHandle;

use crate::{
    AccessToken, GrantError, GrantRecord, IssuerError, Standing, Timestamp, TokenClient,
    TokenEndpoint, TokenSet,
    attempt::Why,
    ports::{Change, GrantId, Ports},
    record::RecordError,
    settle::Unsaved,
    standing::{Verdict, standing},
};

/// An access token with less than this left is not handed out while a refresh is on its way: it
/// could expire between here and the server.
const TOO_SHORT: Duration = Duration::from_secs(60);

pub(crate) type Outcome = Result<AccessToken, GrantError>;
type Rewritten = Result<GrantRecord, GrantError>;
type Shareable = Shared<BoxFuture<'static, Outcome>>;

/// An attempt under way.
struct Flight {
    result: Shareable,
    /// Set when its task ends, however it ends.
    landed: Arc<AtomicBool>,
}

/// Keeps one stored grant working.
///
/// A host makes one per sign-in and clones it freely: clones share one refresh. Several, in one
/// process or in many, are safe too, since the [`RefreshGuard`](crate::RefreshGuard) decides who
/// presents the refresh token; they only share less.
///
/// Its methods run on the host's tokio runtime. A refresh is a task of its own, so a caller that
/// stops waiting does not abandon a request already sent. **A runtime that is shut down does**, a
/// refresh begun behind a caller's back included: a host that ends calls [`finish`](Self::finish)
/// first.
#[derive(Debug, Clone)]
pub struct Grant(pub(crate) Arc<Inner>);

pub(crate) struct Inner {
    pub(crate) id: GrantId,
    pub(crate) endpoint: TokenEndpoint,
    pub(crate) client: TokenClient,
    pub(crate) ports: Ports,
    memory: Mutex<Memory>,
}

/// What need not outlive the process.
#[derive(Default)]
pub(crate) struct Memory {
    /// The attempt under way, shared by everyone who wants its result.
    flight: Option<Flight>,
    /// When the issuer could last not be reached.
    pub(crate) unreachable_at: Option<Timestamp>,
    /// An answer the store did not take.
    pub(crate) unsaved: Option<Arc<Unsaved>>,
    /// The task that goes on storing it.
    pub(crate) saver: Option<JoinHandle<()>>,
    /// The issuer's last error.
    pub(crate) said: Option<IssuerError>,
    /// How often the person signed in or out here.
    pub(crate) sign_ins: u64,
}

impl Memory {
    /// The result of the attempt under way.
    fn under_way(&self) -> Option<Shareable> {
        let flight = self.flight.as_ref()?;
        (!flight.landed.load(Ordering::Acquire)).then(|| flight.result.clone())
    }
}

impl core::fmt::Debug for Inner {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Grant")
            .field("id", &self.id)
            .field("endpoint", &self.endpoint)
            .finish_non_exhaustive()
    }
}

impl Grant {
    /// The sign-in `id`, refreshed at `endpoint` through `client`, over the host's `ports`.
    pub fn new(id: GrantId, endpoint: TokenEndpoint, client: TokenClient, ports: Ports) -> Self {
        Self(Arc::new(Inner {
            id,
            endpoint,
            client,
            ports,
            memory: Mutex::default(),
        }))
    }

    /// An access token to present now.
    ///
    /// One that works is handed out at once. In the last quarter of its life the next one is
    /// fetched behind the caller's back; only a caller left with less than a minute waits for it.
    ///
    /// # Errors
    ///
    /// Why there is none. Only [`GrantError::SignInAgain`] asks a person for anything; the others
    /// pass by themselves, are the host's to repair, or say the person signed out.
    pub async fn access_token(&self) -> Result<AccessToken, GrantError> {
        self.token(Why::Due).await
    }

    /// As [`access_token`](Self::access_token), once at each start of the host: while a person is
    /// being asked to sign in again, the grant is tried now and not at the next hour.
    ///
    /// # Errors
    ///
    /// As [`access_token`](Self::access_token).
    pub async fn access_token_at_start(&self) -> Result<AccessToken, GrantError> {
        self.token(Why::Start).await
    }

    async fn token(&self, why: Why) -> Result<AccessToken, GrantError> {
        let inner = &self.0;
        let record = inner.stored().await?;
        let now = inner.now();
        match inner.judge(&record, now) {
            Verdict::Present {
                token,
                refresh: false,
            } => Ok(token),
            Verdict::Present { token, .. } => {
                let (flight, _) = self.fly(why);
                if token.expires_at() > now.after(TOO_SHORT) {
                    Ok(token)
                } else {
                    flight.await
                }
            }
            // An answer the store did not take may hold the token already.
            Verdict::Nothing(error)
                if inner.memory().unsaved.is_none()
                    && !(matches!(why, Why::Start) && record.state().may_try_at_start(now)) =>
            {
                Err(error)
            }
            Verdict::Refresh | Verdict::Nothing(_) => self.fly(why).0.await,
        }
    }

    /// A token to present in place of `refused`, which a server has just answered `401` to.
    ///
    /// The one stored meanwhile, if there is another. Otherwise a refresh, one for however many
    /// callers were refused the same token, and none while that token is under two minutes old:
    /// a server that refuses new tokens is not helped by newer ones.
    ///
    /// # Errors
    ///
    /// As [`access_token`](Self::access_token).
    pub async fn access_token_refused(&self, refused: &Secret) -> Result<AccessToken, GrantError> {
        // An attempt already under way began without this refusal, so it may end in the same
        // token; the second round starts one that knows.
        for _ in 0..2 {
            let record = self.0.stored().await?;
            if let Verdict::Present { token, .. } = self.0.judge(&record, self.0.now())
                && !token.is(refused)
            {
                return Ok(token);
            }
            let (flight, began_here) = self.fly(Why::Refused(refused.clone()));
            let result = flight.await;
            if began_here || !matches!(&result, Ok(token) if token.is(refused)) {
                return result;
            }
        }
        Err(GrantError::Replaced)
    }

    /// Waits for the refresh under way, if there is one, and stores an answer the store has not
    /// taken yet. For a process or a runtime about to end: dropping either in the middle of a
    /// request is what a kill does, and an issuer that forgives no repeat ends the grant for it.
    ///
    /// Begins no refresh, and returns at once when nothing is outstanding. An issuer that does not
    /// answer, a store that fails and another process with the guard can each keep it for a while,
    /// so a host with little time puts a limit of its own around it.
    ///
    /// # Errors
    ///
    /// [`GrantError::Store`] if an answer could still not be stored, and [`GrantError::Suspending`]
    /// if the system gave too little time to. It is lost with the process.
    pub async fn finish(&self) -> Result<(), GrantError> {
        loop {
            let flight = self.0.memory().under_way();
            let Some(flight) = flight else { break };
            // Its own callers have its result.
            let _ = flight.await;
        }
        if self.0.memory().unsaved.is_none() {
            return Ok(());
        }
        let saved = self.0.while_awake(self.0.save_what_was_not()).await;
        saved.unwrap_or(Err(GrantError::Suspending))
    }

    /// How the sign-in stands, from what is stored. Makes no request.
    ///
    /// # Errors
    ///
    /// [`GrantError::Store`] if the store cannot be read, which says nothing about the sign-in.
    pub async fn standing(&self) -> Result<Standing, GrantError> {
        let record = match self.0.stored().await {
            Ok(record) => record,
            Err(GrantError::SignedOut) => return Ok(Standing::SignedOut),
            Err(GrantError::Record(RecordError::Newer)) => return Ok(Standing::StoredByNewer),
            Err(GrantError::Record(RecordError::Unreadable)) => return Ok(Standing::Unreadable),
            Err(error) => return Err(error),
        };
        let said = self.0.memory().said.clone();
        Ok(standing(&record, self.0.now(), said.as_ref()))
    }

    /// Stores a completed sign-in, over whatever is stored. `host_data` is the host's own document
    /// beside it; `None` keeps the one there.
    ///
    /// A refresh of the sign-in it replaces may still be under way; its answer is dropped.
    ///
    /// An issuer may leave the refresh token out for somebody who has consented before. The stored
    /// one is then neither thrown away nor kept beside the new access token: nothing here can tell
    /// whether the same person signed in, and one person's refresh token must not follow another's
    /// access token.
    ///
    /// # Errors
    ///
    /// [`GrantError::NoRefreshToken`] if `tokens` has none and the stored sign-in does,
    /// [`GrantError::Record`] if a newer release stored this sign-in, which is then left as it is,
    /// or [`GrantError::Store`].
    pub async fn sign_in(
        &self,
        tokens: &TokenSet,
        host_data: Option<&str>,
    ) -> Result<(), GrantError> {
        self.write(&|stored| match stored.map(GrantRecord::read) {
            Some(Err(RecordError::Newer)) => Err(RecordError::Newer.into()),
            Some(Ok(record)) if tokens.refresh_token().is_none() && record.expected().is_some() => {
                Err(GrantError::NoRefreshToken)
            }
            Some(Ok(record)) => Ok(record.signed_in_again(tokens, host_data)),
            Some(Err(RecordError::Unreadable)) | None => {
                Ok(GrantRecord::signed_in(tokens, host_data))
            }
        })
        .await?;
        self.0.forget();
        Ok(())
    }

    /// Changes the host's own document, by what is stored when the write happens. Never waits for a
    /// refresh, and a refresh under way keeps the change.
    ///
    /// # Errors
    ///
    /// [`GrantError::SignedOut`] if nothing is stored, [`GrantError::Record`] if what is there is
    /// not this release's to change, or [`GrantError::Store`].
    pub async fn update_host_data(
        &self,
        change: impl Fn(Option<&str>) -> Option<String> + Send + Sync,
    ) -> Result<(), GrantError> {
        self.write(&|stored| {
            let record = GrantRecord::read(stored.ok_or(GrantError::SignedOut)?)?;
            let next = change(record.host_data());
            Ok(record.with_host_data(next.as_deref()))
        })
        .await
    }

    /// Erases the sign-in. Never waits for a refresh: an answer that comes afterwards finds nothing
    /// to be written over, and no caller is given its token.
    ///
    /// # Errors
    ///
    /// [`GrantError::Store`].
    pub async fn sign_out(&self) -> Result<(), GrantError> {
        let erased = self.0.ports.store.erase(&self.0.id).await;
        erased.map_err(GrantError::Store)?;
        self.0.forget();
        Ok(())
    }

    /// Stores what `next` makes of the record, or fails as it does.
    async fn write(
        &self,
        next: &(dyn Fn(Option<&[u8]>) -> Rewritten + Send + Sync),
    ) -> Result<(), GrantError> {
        let refused = Mutex::new(None);
        let decide = |stored: Option<&[u8]>| {
            let (change, error) = match next(stored) {
                Ok(record) => (Change::Write(record.to_bytes()), None),
                Err(error) => (Change::Keep, Some(error)),
            };
            *lock(&refused) = error;
            change
        };
        let written = self.0.ports.store.replace(&self.0.id, &decide).await;
        written.map_err(GrantError::Store)?;
        let refused = lock(&refused).take();
        refused.map_or(Ok(()), Err)
    }

    /// Joins the attempt under way, or begins one for `why`. Says whether it began here.
    fn fly(&self, why: Why) -> (Shareable, bool) {
        let mut memory = self.0.memory();
        if let Some(flight) = memory.under_way() {
            return (flight, false);
        }
        let landed = Arc::new(AtomicBool::new(false));
        let landing = Landing(Arc::clone(&landed));
        let inner = Arc::clone(&self.0);
        let attempt = tokio::spawn(async move {
            let _landing = landing;
            inner.refresh(why).await
        });
        let result = async move { attempt.await.unwrap_or(Err(GrantError::Interrupted)) }
            .boxed()
            .shared();
        memory.flight = Some(Flight {
            result: result.clone(),
            landed,
        });
        (result, true)
    }
}

/// Marks an attempt as over when its task is dropped, a panic and a stopped runtime included, so
/// that none is waited for that can no longer end.
struct Landing(Arc<AtomicBool>);

impl Drop for Landing {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

impl Inner {
    pub(crate) fn now(&self) -> Timestamp {
        self.ports.clock.now()
    }

    pub(crate) fn memory(&self) -> MutexGuard<'_, Memory> {
        lock(&self.memory)
    }

    pub(crate) fn judge(&self, record: &GrantRecord, now: Timestamp) -> Verdict {
        Verdict::of(record, now, self.memory().said.as_ref())
    }

    /// The record as stored now.
    pub(crate) async fn stored(&self) -> Result<GrantRecord, GrantError> {
        let read = self.ports.store.read(&self.id).await;
        let bytes = read.map_err(GrantError::Store)?;
        Ok(GrantRecord::read(&bytes.ok_or(GrantError::SignedOut)?)?)
    }

    /// Drops what was known of a sign-in that is no longer there. An answer for it that still waits
    /// is dropped when it finds the record gone or another's, and reported then.
    fn forget(&self) {
        let mut memory = self.memory();
        memory.unreachable_at = None;
        memory.said = None;
        memory.sign_ins += 1;
    }
}

/// Locks `mutex`. Nothing here panics while holding one, and a poisoned lock must not take the
/// sign-in with it.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
