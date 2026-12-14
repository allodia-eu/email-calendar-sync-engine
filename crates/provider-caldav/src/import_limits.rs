//! What a provider has read of each collection's import limits, for events and cards alike.
//!
//! A host may call an importer with one object at a time, so reading the limits per call would
//! cost a `PROPFIND` per object. They are read once per collection and kept for [`MAX_AGE`], the
//! age the listing of a collection's `UID`s is kept for too (`uid_listing`): one rule for what an
//! import remembers of a collection. A limit gone stale in that time is harmless, since it only
//! gates what is sent early: the server still refuses an object it will not take, and that
//! refusal is classified as for any other (`CalDavError::write_refusal`). A read that failed is
//! not kept, so the next object asks again. One entry lives as long as the provider, one per
//! collection imported into.

use std::{
    collections::BTreeMap,
    sync::{Mutex, PoisonError},
    time::Duration,
};

use tokio::time::Instant;

/// How long what an import has read of a collection is trusted before it is read again.
pub(crate) const MAX_AGE: Duration = Duration::from_secs(300);

/// The limits of each collection read so far, keyed by the collection's id.
#[derive(Debug)]
pub(crate) struct Limits<T>(Mutex<BTreeMap<String, (Instant, T)>>);

impl<T> Default for Limits<T> {
    fn default() -> Self {
        Self(Mutex::new(BTreeMap::new()))
    }
}

impl<T: Clone> Limits<T> {
    /// The limits kept for `collection`, if they were read less than [`MAX_AGE`] ago.
    pub(crate) fn get(&self, collection: &str) -> Option<T> {
        let kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let (read, limits) = kept.get(collection)?;
        (read.elapsed() <= MAX_AGE).then(|| limits.clone())
    }

    /// Keeps `limits` for `collection`.
    pub(crate) fn keep(&self, collection: &str, limits: &T) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(collection.to_owned(), (Instant::now(), limits.clone()));
    }
}
