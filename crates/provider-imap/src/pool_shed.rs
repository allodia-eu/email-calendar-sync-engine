//! What the endpoint's registry asks of a pool: how recently it was used, whether it may be
//! shed, and a signal when a connection comes to rest (`crate::registry`).

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use tokio::{sync::Notify, time::Instant};

use super::ImapPool;

/// One caller's demand on a pool, withdrawn when it ends.
pub(super) struct Demand<'a>(&'a AtomicUsize);

impl<'a> Demand<'a> {
    pub(super) fn new(count: &'a AtomicUsize) -> Self {
        count.fetch_add(1, Ordering::SeqCst);
        Self(count)
    }
}

impl Drop for Demand<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl<S> ImapPool<S> {
    /// Closes the connections resting here, unless a worker has one out or a caller is about to
    /// take one: the endpoint's way of freeing sockets for another subject when its ceiling is
    /// reached. A watch's connection is not resting, so it is never closed. Whether any was
    /// closed.
    pub(crate) fn shed_parked(&self) -> bool {
        if self.workers.load(Ordering::SeqCst) != 0 || self.demand.load(Ordering::SeqCst) != 0 {
            return false;
        }
        let mut parked = self
            .parked
            .lock()
            .expect("pool parked-connection mutex poisoned");
        let any = !parked.is_empty();
        parked.clear();
        any
    }

    /// Has the pool signal `rest` whenever a connection comes to rest in it. Once.
    pub(crate) fn signal_rest_to(&self, rest: &Arc<Notify>) {
        let _ = self.rest.set(Arc::clone(rest));
    }

    /// When a connection was last taken from or given back to the pool.
    pub(crate) fn last_used(&self) -> Instant {
        *self
            .last_used
            .lock()
            .expect("pool last-used mutex poisoned")
    }

    pub(super) fn touch(&self) {
        *self
            .last_used
            .lock()
            .expect("pool last-used mutex poisoned") = Instant::now();
    }

    pub(super) fn signal_rest(&self) {
        if let Some(rest) = self.rest.get() {
            rest.notify_waiters();
        }
    }
}

#[cfg(test)]
#[path = "pool_shed_tests.rs"]
mod tests;
