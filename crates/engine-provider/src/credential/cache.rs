//! A bounded cache keyed by [`CredentialSubject`], for what an endpoint keeps per user.
//!
//! An endpoint shared by many users keeps authenticated state (a JMAP session, a discovered
//! calendar home, a request gate) per subject, never per origin: two users of one server have
//! different sessions. The cache is bounded by [`EndpointLimits`], whose defaults apply to a
//! host that sets nothing: an entry idle for the TTL goes, and past the size cap the least
//! recently used goes. An evicted subject only costs the next request a rebuild.

use core::{fmt, time::Duration};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
};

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
    value: Arc<V>,
    used: Instant,
    /// Position in the use order: the key into [`State::order`].
    seq: u64,
}

struct State<V> {
    entries: HashMap<CredentialSubject, Entry<V>>,
    /// Subjects from the least to the most recently used, so the one to forget is found
    /// without a scan.
    order: BTreeMap<u64, CredentialSubject>,
    next_seq: u64,
    next_sweep: Option<Instant>,
}

/// What an endpoint keeps for each subject, bounded by [`EndpointLimits`].
///
/// A value is shared by `Arc`: a reader holds one and keeps working with it. **An entry some
/// reader still holds is never forgotten** (not on idle, not at the size cap), so a long-lived
/// client never ends up beside a second value minted for its subject (two request gates would
/// double the budget they exist to enforce). The cap can therefore be passed while many
/// subjects are in use: the size cap does not apply to held entries. Only
/// [`invalidate`](Self::invalidate) removes an entry whatever holds it. `make` in
/// [`get_or_insert_with`](Self::get_or_insert_with) and
/// [`replace_if_current`](Self::replace_if_current) runs under the lock and must not touch the
/// cache.
pub struct SubjectCache<V> {
    limits: EndpointLimits,
    state: Mutex<State<V>>,
}

impl<V> fmt::Debug for SubjectCache<V> {
    /// Counts only: a subject names a user.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SubjectCache")
            .field(
                "len",
                &self.state.lock().expect("subject cache lock").entries.len(),
            )
            .field("limits", &self.limits)
            .finish()
    }
}

impl<V> State<V> {
    fn touch(&mut self, subject: &CredentialSubject, now: Instant) {
        let seq = self.next_seq;
        self.next_seq += 1;
        if let Some(entry) = self.entries.get_mut(subject) {
            self.order.remove(&entry.seq);
            entry.seq = seq;
            entry.used = now;
            self.order.insert(seq, subject.clone());
        }
    }

    fn remove(&mut self, subject: &CredentialSubject) -> bool {
        match self.entries.remove(subject) {
            Some(entry) => {
                self.order.remove(&entry.seq);
                true
            }
            None => false,
        }
    }

    /// Drops what has been idle past the TTL and nobody holds. Runs at most once in a quarter
    /// of the TTL, and looks only at the entries old enough to go: its cost is the number of
    /// those (a held one is stepped over each time), not the number of subjects kept.
    fn sweep(&mut self, now: Instant, ttl: Duration) {
        if self.next_sweep.is_some_and(|due| now < due) {
            return;
        }
        self.next_sweep = Some(now + ttl / 4);
        let expired: Vec<_> = self
            .order
            .values()
            .take_while(|subject| {
                self.entries
                    .get(*subject)
                    .is_some_and(|entry| now.saturating_duration_since(entry.used) >= ttl)
            })
            .filter(|subject| {
                self.entries
                    .get(*subject)
                    .is_some_and(|entry| Arc::strong_count(&entry.value) == 1)
            })
            .cloned()
            .collect();
        for subject in expired {
            self.remove(&subject);
        }
    }

    /// Makes room for one more: forgets the least recently used entry nobody holds.
    fn make_room(&mut self, max: usize) {
        if self.entries.len() < max {
            return;
        }
        let evictable = self
            .order
            .values()
            .find(|subject| {
                self.entries
                    .get(*subject)
                    .is_some_and(|entry| Arc::strong_count(&entry.value) == 1)
            })
            .cloned();
        if let Some(subject) = evictable {
            self.remove(&subject);
        }
    }
}

impl<V> SubjectCache<V> {
    /// An empty cache bounded by `limits`.
    #[must_use]
    pub fn new(limits: EndpointLimits) -> Self {
        Self {
            limits,
            state: Mutex::new(State {
                entries: HashMap::new(),
                order: BTreeMap::new(),
                next_seq: 0,
                next_sweep: None,
            }),
        }
    }

    /// The limits in force.
    #[must_use]
    pub fn limits(&self) -> EndpointLimits {
        self.limits
    }

    /// The entry for `subject`, if it is there; reading renews it. An entry idle past the TTL
    /// that nobody holds is gone.
    pub fn get(&self, subject: &CredentialSubject) -> Option<Arc<V>> {
        let now = Instant::now();
        let mut state = self.state.lock().expect("subject cache lock");
        state.sweep(now, self.limits.idle_ttl);
        let entry = state.entries.get(subject)?;
        if now.saturating_duration_since(entry.used) >= self.limits.idle_ttl
            && Arc::strong_count(&entry.value) == 1
        {
            state.remove(subject);
            return None;
        }
        let value = Arc::clone(&entry.value);
        state.touch(subject, now);
        Some(value)
    }

    /// Stores `value` for `subject`, replacing any entry, first dropping what has gone idle and
    /// then the least recently used entry nobody holds if the cache is full.
    pub fn insert(&self, subject: &CredentialSubject, value: Arc<V>) {
        let now = Instant::now();
        let mut state = self.state.lock().expect("subject cache lock");
        state.sweep(now, self.limits.idle_ttl);
        state.remove(subject);
        state.make_room(self.limits.max_subjects);
        Self::put(&mut state, subject, value, now);
    }

    fn put(state: &mut State<V>, subject: &CredentialSubject, value: Arc<V>, now: Instant) {
        let seq = state.next_seq;
        state.next_seq += 1;
        state.order.insert(seq, subject.clone());
        state.entries.insert(
            subject.clone(),
            Entry {
                value,
                used: now,
                seq,
            },
        );
    }

    /// The entry for `subject`, built by `make` when there is none. `make` runs under the
    /// cache's lock, so racing callers on a new subject share one value; it must be quick and
    /// must not use the cache.
    pub fn get_or_insert_with(
        &self,
        subject: &CredentialSubject,
        make: impl FnOnce() -> V,
    ) -> Arc<V> {
        let now = Instant::now();
        let mut state = self.state.lock().expect("subject cache lock");
        state.sweep(now, self.limits.idle_ttl);
        if let Some(entry) = state.entries.get(subject) {
            let held = Arc::strong_count(&entry.value) > 1;
            if held || now.saturating_duration_since(entry.used) < self.limits.idle_ttl {
                let value = Arc::clone(&entry.value);
                state.touch(subject, now);
                return value;
            }
            state.remove(subject);
        }
        state.make_room(self.limits.max_subjects);
        let value = Arc::new(make());
        Self::put(&mut state, subject, Arc::clone(&value), now);
        value
    }

    /// Forgets `subject` (a refused credential, a changed session), whoever holds its value.
    /// Returns whether it was there.
    pub fn invalidate(&self, subject: &CredentialSubject) -> bool {
        self.state
            .lock()
            .expect("subject cache lock")
            .remove(subject)
    }

    /// Forgets `subject`'s entry only if it is still `value`: a client whose copy went stale
    /// must not drop the newer one that replaced it. Returns whether it was dropped.
    pub fn invalidate_if_current(&self, subject: &CredentialSubject, value: &Arc<V>) -> bool {
        let mut state = self.state.lock().expect("subject cache lock");
        let current = state
            .entries
            .get(subject)
            .is_some_and(|entry| Arc::ptr_eq(&entry.value, value));
        current && state.remove(subject)
    }

    /// Puts what `make` gives in place of `subject`'s entry, only if that entry is still `value`: a
    /// subject forgotten or renewed meanwhile stays as it is. Returns whether it was replaced.
    ///
    /// The check and the replacement are one step under the cache's lock, so an
    /// [`invalidate`](Self::invalidate) comes before both or after both and is never undone.
    /// `make` runs under the lock too: it must be quick and must not use the cache.
    pub fn replace_if_current(
        &self,
        subject: &CredentialSubject,
        value: &Arc<V>,
        make: impl FnOnce() -> Arc<V>,
    ) -> bool {
        let mut state = self.state.lock().expect("subject cache lock");
        let Some(entry) = state
            .entries
            .get_mut(subject)
            .filter(|entry| Arc::ptr_eq(&entry.value, value))
        else {
            return false;
        };
        entry.value = make();
        state.touch(subject, Instant::now());
        true
    }

    /// How many subjects are remembered, idle ones not yet dropped included.
    #[must_use]
    pub fn len(&self) -> usize {
        self.state.lock().expect("subject cache lock").entries.len()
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
