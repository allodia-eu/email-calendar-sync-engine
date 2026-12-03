//! The pools an endpoint keeps, one per (server, subject), and the sockets they share
//! (`docs/design/credential-source.md`, "Direct host").
//!
//! An IMAP socket is authenticated, so unlike an HTTP connection it can never serve another
//! user: the registry is keyed by server and [`CredentialSubject`], and a pool is handed only to
//! a bind of its own subject. Each pool has the per-subject ceiling it always had
//! ([`crate::pool`]); the registry adds a process-wide one.
//!
//! **The process ceiling counts sockets.** Every connection a pool dials holds a permit of one
//! semaphore until it is dropped, so a connection resting, borrowed or watching counts alike. A
//! dial that finds no permit first asks the registry to close the resting connections of the
//! least recently bound pool that has no worker out ([`ImapPool::shed_parked`]); a watch's
//! connection is not resting, so a watch is never closed this way. When nothing can be freed the
//! dial waits for a socket under the dial deadline and fails `Retryable` when it passes: never
//! unbounded.
//!
//! **A pool is forgotten only when nothing else holds it**: after its idle time, and when the
//! registry is full, and only if no account, provider, watch or worker still has it, since a
//! second pool for one subject would be a second budget.

use core::time::Duration;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use engine_provider::{CredentialSubject, Deadlines};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore},
    time::Instant,
};

use crate::{error::ImapError, pool::ImapPool};

/// What an endpoint keeps, and for how long.
///
/// The defaults bound a host that sets nothing; a host overrides them where it builds the
/// endpoint, since only it knows how many users it serves and how long they stay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImapLimits {
    per_subject_max: usize,
    process_max: usize,
    idle_ttl: Duration,
    max_subjects: usize,
}

impl Default for ImapLimits {
    fn default() -> Self {
        Self::new()
    }
}

impl ImapLimits {
    /// Five connections for each subject (the pool's own ceiling), 256 sockets in the process,
    /// a pool forgotten after five minutes idle, at most 10,000 pools.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            per_subject_max: crate::pool::DEFAULT_MAX_CONNECTIONS,
            process_max: 256,
            idle_ttl: Duration::from_mins(5),
            max_subjects: 10_000,
        }
    }

    /// No process ceiling and a single pool: what one account connecting on its own needs.
    pub(crate) const fn unbounded() -> Self {
        Self {
            process_max: Semaphore::MAX_PERMITS,
            max_subjects: 1,
            ..Self::new()
        }
    }

    /// At most `max` connections for one subject, workers and watches together (at least one).
    #[must_use]
    pub const fn with_per_subject_max(mut self, max: usize) -> Self {
        self.per_subject_max = if max == 0 { 1 } else { max };
        self
    }

    /// At most `max` sockets in the process, across every subject (at least one).
    #[must_use]
    pub const fn with_process_max(mut self, max: usize) -> Self {
        self.process_max = if max == 0 { 1 } else { max };
        self
    }

    /// Forgets a pool nothing holds after `ttl` unbound.
    #[must_use]
    pub const fn with_idle_ttl(mut self, ttl: Duration) -> Self {
        self.idle_ttl = ttl;
        self
    }

    /// Remembers at most `max` pools (at least one), forgetting the least recently bound that
    /// nothing holds. A pool something holds is never forgotten, so the count can pass `max`
    /// while many are in use; the sockets stay under the process ceiling regardless.
    #[must_use]
    pub const fn with_max_subjects(mut self, max: usize) -> Self {
        self.max_subjects = if max == 0 { 1 } else { max };
        self
    }

    pub(crate) const fn per_subject(self) -> usize {
        self.per_subject_max
    }
}

/// Whose pool: the server the connection dials and the subject that signs in.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct PoolKey {
    server: String,
    subject: CredentialSubject,
}

impl PoolKey {
    pub(crate) fn new(addr: &str, server_name: &str, subject: &CredentialSubject) -> Self {
        Self {
            server: format!("{addr}|{server_name}"),
            subject: subject.clone(),
        }
    }
}

struct Entry<S, K> {
    pool: Arc<ImapPool<S>>,
    kept: K,
    bound: Instant,
}

/// The pools of one endpoint, with what its first session of each said (`K`).
pub(crate) struct Registry<S, K> {
    limits: ImapLimits,
    sockets: Arc<Semaphore>,
    pools: Mutex<HashMap<PoolKey, Entry<S, K>>>,
}

impl<S, K: Clone> Registry<S, K> {
    pub(crate) fn new(limits: ImapLimits) -> Arc<Self> {
        Arc::new(Self {
            limits,
            sockets: Arc::new(Semaphore::new(limits.process_max)),
            pools: Mutex::new(HashMap::new()),
        })
    }

    /// The pool bound for `key`, if there is one: it counts as bound now.
    pub(crate) fn get(&self, key: &PoolKey) -> Option<(Arc<ImapPool<S>>, K)> {
        let mut pools = self.pools.lock().expect("registry lock");
        self.sweep(&mut pools);
        let entry = pools.get_mut(key)?;
        entry.bound = Instant::now();
        Some((Arc::clone(&entry.pool), entry.kept.clone()))
    }

    /// Keeps `pool` for `key`, unless a pool is already kept for it (two first binds racing),
    /// in which case that one is returned and `pool` is dropped.
    pub(crate) fn put(
        &self,
        key: PoolKey,
        pool: Arc<ImapPool<S>>,
        kept: K,
    ) -> (Arc<ImapPool<S>>, K) {
        let mut pools = self.pools.lock().expect("registry lock");
        if let Some(entry) = pools.get_mut(&key) {
            entry.bound = Instant::now();
            return (Arc::clone(&entry.pool), entry.kept.clone());
        }
        self.sweep(&mut pools);
        if pools.len() >= self.limits.max_subjects {
            let oldest = pools
                .iter()
                .filter(|(_, entry)| Arc::strong_count(&entry.pool) == 1)
                .min_by_key(|(_, entry)| entry.bound)
                .map(|(key, _)| key.clone());
            if let Some(oldest) = oldest {
                pools.remove(&oldest);
            }
        }
        pools.insert(
            key,
            Entry {
                pool: Arc::clone(&pool),
                kept: kept.clone(),
                bound: Instant::now(),
            },
        );
        (pool, kept)
    }

    /// Forgets `subject`'s pools (sign-out). Accounts holding one keep it and finish normally.
    pub(crate) fn forget(&self, subject: &CredentialSubject) {
        self.pools
            .lock()
            .expect("registry lock")
            .retain(|key, _| &key.subject != subject);
    }

    /// How many pools are kept.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.pools.lock().expect("registry lock").len()
    }

    /// Drops what has been idle past the TTL and is held by nobody else.
    fn sweep(&self, pools: &mut HashMap<PoolKey, Entry<S, K>>) {
        let now = Instant::now();
        pools.retain(|_, entry| {
            Arc::strong_count(&entry.pool) > 1
                || now.saturating_duration_since(entry.bound) < self.limits.idle_ttl
        });
    }

    /// Closes the resting connections of the least recently bound pool that has some and no
    /// worker out. Whether any was closed.
    fn reclaim(&self) -> bool {
        let pools = self.pools.lock().expect("registry lock");
        let mut by_age: Vec<_> = pools.values().collect();
        by_age.sort_by_key(|entry| entry.bound);
        by_age.into_iter().any(|entry| entry.pool.shed_parked())
    }

    /// The process's sockets, for a dial: it keeps the semaphore alive, so an account that
    /// outlives its endpoint (one that connected on its own) still dials, and only asks the
    /// registry for sockets while the registry is there.
    pub(crate) fn sockets(self: &Arc<Self>) -> Sockets
    where
        S: Send + Sync + 'static,
        K: Send + Sync + 'static,
    {
        let registry: Arc<dyn Reclaim> = Arc::clone(self) as Arc<dyn Reclaim>;
        Sockets {
            semaphore: Arc::clone(&self.sockets),
            registry: Arc::downgrade(&registry),
        }
    }

    /// A socket of the process ceiling: see [`Sockets::acquire`].
    ///
    /// # Errors
    ///
    /// As [`Sockets::acquire`].
    pub(crate) async fn socket(self: &Arc<Self>) -> Result<OwnedSemaphorePermit, ImapError>
    where
        S: Send + Sync + 'static,
        K: Send + Sync + 'static,
    {
        self.sockets().acquire().await
    }
}

/// What frees sockets when the ceiling is reached.
trait Reclaim: Send + Sync {
    /// Whether anything was freed.
    fn reclaim(&self) -> bool;
}

impl<S: Send + Sync, K: Clone + Send + Sync> Reclaim for Registry<S, K> {
    fn reclaim(&self) -> bool {
        Registry::reclaim(self)
    }
}

/// The sockets of the process ceiling, as a dial reaches them.
#[derive(Clone)]
pub(crate) struct Sockets {
    semaphore: Arc<Semaphore>,
    registry: std::sync::Weak<dyn Reclaim>,
}

impl Sockets {
    /// A socket for a connection about to be dialled: freed from a pool resting on one when none
    /// is free, otherwise waited for under the dial deadline.
    ///
    /// # Errors
    ///
    /// [`ImapError::Io`] (`TimedOut`, `Retryable`) when no socket frees within the deadline.
    pub(crate) async fn acquire(&self) -> Result<OwnedSemaphorePermit, ImapError> {
        let waiting = async {
            loop {
                if let Ok(socket) = Arc::clone(&self.semaphore).try_acquire_owned() {
                    return socket;
                }
                if !self
                    .registry
                    .upgrade()
                    .is_some_and(|registry| registry.reclaim())
                {
                    return Arc::clone(&self.semaphore)
                        .acquire_owned()
                        .await
                        .expect("the socket semaphore is never closed");
                }
            }
        };
        tokio::time::timeout(Deadlines::STANDARD.dial(), waiting)
            .await
            .map_err(|_| {
                ImapError::Io(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "no socket of the endpoint's ceiling came free in time",
                ))
            })
    }
}

#[cfg(test)]
#[path = "registry_tests.rs"]
mod tests;
