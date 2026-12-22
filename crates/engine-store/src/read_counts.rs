//! The counts a [`StoreRead`](crate::StoreRead) returns.

/// Counts of the derived index rows an object holds, one field per derived kind.
///
/// Returned by [`StoreRead::index_row_counts`](crate::StoreRead::index_row_counts) for contract
/// verification and diagnostics: the searchable query path is the per-store executor, not this
/// surface. `fts`, `message`, and `event_index` are 0 or 1 (one row per
/// object); the junction counts are unbounded.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IndexRowCounts {
    /// Full-text documents (0 or 1).
    pub fts: usize,
    /// Materialized occurrences.
    pub occurrences: usize,
    /// Stored mail rows (0 or 1).
    pub message: usize,
    /// Mail address-junction rows.
    pub addresses: usize,
    /// Membership rows.
    pub memberships: usize,
    /// Event scalar-index rows (0 or 1).
    pub event_index: usize,
    /// Event participant-junction rows.
    pub participants: usize,
}

impl IndexRowCounts {
    /// Returns `true` if the object has no derived rows of any kind.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.fts == 0
            && self.occurrences == 0
            && self.message == 0
            && self.addresses == 0
            && self.memberships == 0
            && self.event_index == 0
            && self.participants == 0
    }
}

/// How many messages one mailbox holds and how many of them are unread, as the index counts them
/// ([`StoreRead::mailbox_counts`](crate::StoreRead::mailbox_counts)).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct MailboxCounts {
    /// The messages filed in the mailbox.
    pub total: usize,
    /// Those that are unread: neither `$seen` nor `$draft`
    /// ([`MailFlags::is_unread`](engine_core::mail::MailFlags::is_unread), the rule of
    /// `Message::is_unread`), as the row shows them, so a change still queued is counted.
    pub unread: usize,
}
