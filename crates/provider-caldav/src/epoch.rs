//! The cursor epoch: every cursor this adapter returns starts with `dav1:`.
//!
//! The prefix says which spelling rule the ids a cursor's scope holds were written under. A
//! cursor without it was written before ids were canonical, so the rows it covers may hold a
//! spelling of an href no listing will name again; it is not continued, and the pass is a full,
//! unwindowed snapshot that replaces them. The inner cursor (a server's sync-token, or a CTag in
//! the form [`crate::ctag_sync`] reads) goes to the server bare. A later change to the rule bumps
//! the number.

use engine_core::sync::{SyncObject, SyncState};
use engine_provider::ScopeSync;

/// What every returned cursor starts with.
const EPOCH: &str = "dav1:";

/// `cursor` as the epoch this adapter returns: what a pass returns, and what an import's cursor
/// is, since a host hands either one to the next sync.
#[must_use]
pub(crate) fn wrap(cursor: &SyncState) -> SyncState {
    SyncState::new(format!("{EPOCH}{}", cursor.as_str()))
}

/// The cursor a pass continues from, or `None` for a pass that is a snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Continuation {
    /// The inner cursor, when `cursor` carried the epoch.
    pub inner: Option<SyncState>,
    /// Whether there was a cursor that did not carry it: written under an older rule, so dropped.
    pub stale: bool,
}

impl Continuation {
    /// Reads `cursor`: the epoch is stripped first, before anything asks what the rest is.
    pub(crate) fn of(cursor: Option<&SyncState>) -> Self {
        let Some(cursor) = cursor else {
            return Self {
                inner: None,
                stale: false,
            };
        };
        match cursor.as_str().strip_prefix(EPOCH) {
            Some(inner) => Self {
                inner: Some(SyncState::new(inner)),
                stale: false,
            },
            None => Self {
                inner: None,
                stale: true,
            },
        }
    }
}

/// `sync` with its next cursor in the current epoch.
pub(crate) fn in_epoch<T: SyncObject>(sync: ScopeSync<T>) -> ScopeSync<T> {
    let next = wrap(&sync.next_cursor);
    ScopeSync::new(sync.update, next)
}

#[cfg(test)]
mod tests {
    use engine_core::sync::SyncState;

    use super::{Continuation, wrap};

    #[test]
    fn a_cursor_carries_the_epoch_and_loses_it_on_the_way_in() {
        let wrapped = wrap(&SyncState::new("ctag:abc"));
        assert_eq!(wrapped.as_str(), "dav1:ctag:abc");
        let read = Continuation::of(Some(&wrapped));
        assert_eq!(read.inner, Some(SyncState::new("ctag:abc")));
        assert!(!read.stale);
    }

    #[test]
    fn a_cursor_without_the_epoch_is_stale_and_no_cursor_is_not() {
        let old = SyncState::new("ctag:abc");
        assert_eq!(
            Continuation::of(Some(&old)),
            Continuation {
                inner: None,
                stale: true
            }
        );
        assert_eq!(
            Continuation::of(None),
            Continuation {
                inner: None,
                stale: false
            }
        );
    }
}
