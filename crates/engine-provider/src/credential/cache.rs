//! A bounded cache keyed by [`CredentialSubject`], for what an endpoint keeps per user.
//!
//! An endpoint shared by many users keeps authenticated state (a JMAP session, a discovered
//! calendar home, a request gate) per subject, never per origin: two users of one server have
//! different sessions. The cache is bounded by [`EndpointLimits`], whose defaults apply to a
//! host that sets nothing: an entry idle for the TTL goes, and past the size cap the least
//! recently used goes. An evicted subject only costs the next request a rebuild.

use core::{fmt, time::Duration};
use std::{collections::HashMap, sync::Mutex};

use tokio::time::Instant;

use super::CredentialSubject;

const DEFAULT_MAX_SUBJECTS: usize = 10_000;
const DEFAULT_IDLE_TTL: Duration = Duration::from_mins(15);

/// How many subjects an endpoint remembers, and for how long it remembers an idle one.
///
/// The defaults bound a host that sets nothing; a host overrides them where it builds the
/// endpoint, since only it knows how many users it serves and how long they stay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EndpointLimits {
    max_subjects: usize,
    idle_ttl: Duration,
}

impl Default for EndpointLimits {
    fn default() -> Self {
        Self::new()
    }
}

impl EndpointLimits {
    /// 10,000 subjects, each forgotten after 15 minutes idle.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            max_subjects: DEFAULT_MAX_SUBJECTS,
            idle_ttl: DEFAULT_IDLE_TTL,
        }
    }

    /// Remembers at most `max` subjects (at least one).
    #[must_use]
    pub const fn with_max_subjects(mut self, max: usize) -> Self {
        self.max_subjects = if max == 0 { 1 } else { max };
        self
    }

    /// Forgets a subject idle for `ttl`.
    #[must_use]
    pub const fn with_idle_ttl(mut self, ttl: Duration) -> Self {
        self.idle_ttl = ttl;
        self
    }

    /// The most subjects remembered.
    #[must_use]
    pub const fn max_subjects(&self) -> usize {
        self.max_subjects
    }

    /// How long an idle subject is remembered.
    #[must_use]
    pub const fn idle_ttl(&self) -> Duration {
        self.idle_ttl
    }
}

struct Entry<V> {
    value: V,
    used: Instant,
}

/// What an endpoint keeps for each subject, bounded by [`EndpointLimits`].
///
/// Values are cheap clones (an `Arc` or a small record): a read hands out a copy.
pub struct SubjectCache<V> {
    limits: EndpointLimits,
    entries: Mutex<HashMap<CredentialSubject, Entry<V>>>,
}

impl<V> fmt::Debug for SubjectCache<V> {
    /// Counts only: a subject names a user.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SubjectCache")
            .field(
                "len",
                &self.entries.lock().expect("subject cache lock").len(),
            )
            .field("limits", &self.limits)
            .finish()
    }
}

impl<V: Clone> SubjectCache<V> {
    /// An empty cache bounded by `limits`.
    #[must_use]
    pub fn new(limits: EndpointLimits) -> Self {
        Self {
            limits,
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// The limits in force.
    #[must_use]
    pub fn limits(&self) -> EndpointLimits {
        self.limits
    }

    /// The entry for `subject`, if it is there and not idle past the TTL; reading renews it.
    pub fn get(&self, subject: &CredentialSubject) -> Option<V> {
        let now = Instant::now();
        let mut entries = self.entries.lock().expect("subject cache lock");
        let entry = entries.get_mut(subject)?;
        if now.saturating_duration_since(entry.used) >= self.limits.idle_ttl {
            entries.remove(subject);
            return None;
        }
        entry.used = now;
        Some(entry.value.clone())
    }

    /// Stores `value` for `subject`, first dropping what has gone idle, then the least recently
    /// used if the cache is full.
    pub fn insert(&self, subject: &CredentialSubject, value: V) {
        let now = Instant::now();
        let mut entries = self.entries.lock().expect("subject cache lock");
        entries.retain(|_, e| now.saturating_duration_since(e.used) < self.limits.idle_ttl);
        if !entries.contains_key(subject) && entries.len() >= self.limits.max_subjects {
            let oldest = entries
                .iter()
                .min_by_key(|(_, e)| e.used)
                .map(|(s, _)| s.clone());
            if let Some(oldest) = oldest {
                entries.remove(&oldest);
            }
        }
        entries.insert(subject.clone(), Entry { value, used: now });
    }

    /// The entry for `subject`, built by `make` when there is none. `make` runs without the
    /// lock held, so two callers racing on a new subject may both build; the second insert wins.
    pub fn get_or_insert_with(&self, subject: &CredentialSubject, make: impl FnOnce() -> V) -> V {
        if let Some(found) = self.get(subject) {
            return found;
        }
        let value = make();
        self.insert(subject, value.clone());
        value
    }

    /// Forgets `subject` (a refused credential, a changed session). Returns whether it was there.
    pub fn invalidate(&self, subject: &CredentialSubject) -> bool {
        self.entries
            .lock()
            .expect("subject cache lock")
            .remove(subject)
            .is_some()
    }

    /// How many subjects are remembered, idle ones not yet dropped included.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.lock().expect("subject cache lock").len()
    }

    /// Whether nothing is remembered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
#[path = "cache_tests.rs"]
mod tests;
