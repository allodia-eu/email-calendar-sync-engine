//! `engine-store` — the store concurrency contract for the PIM sync engine.
//!
//! This crate owns the async [`Store`] trait, the lease and fencing types that
//! serialize writers, the [`ApplyBatch`]/[`DerivedWrite`] shapes committed
//! atomically per scope, the outbox op state machine, a reusable [`contract`]
//! test suite every store backend must pass, and an in-memory reference store
//! ([`mem`]).
//!
//! `store-and-sync.md` is authoritative for the concurrency model. The store is
//! **mechanical**: it performs no normalization, text extraction, or recurrence
//! expansion — pure `engine-core` code precomputes the derived rows before the
//! call. At-rest encryption is a *construction* detail of a concrete backend
//! (`store-sqlite`), not part of this contract: the trait is encryption-agnostic.

mod apply;
mod contact;
pub mod contract;
mod error;
mod label_rewrite;
mod lease;
mod list_order;
mod list_page;
pub mod mem;
mod order;
mod outbox;
mod place;
mod read;
mod read_counts;
mod removal;
mod replaced;
mod schema_status;
mod settle;
mod source;
mod store;
mod watch;

pub use apply::{
    ApplyBatch, DerivedWrite, FtsField, FtsRow, OccurrenceRow, PendingReconciliation, PruneReport,
    SweepReport, SyncApplied, TzdataVersion,
};
pub use contact::{
    CachedContactPhoto, ContactPhotoCache, ContactPhotoFile, ContactSourceAvailability,
    ContactSourceSnapshot, ContactStore, PhotoCacheTtl,
};
pub use error::{Result, StoreError};
pub use label_rewrite::LabelRewrite;
pub use lease::{
    Clock, FenceToken, LeaseRequest, ManualClock, OpLease, SyncClaim, SyncLease, WorkerId,
};
pub use list_order::{
    MailFilter, MailListScope, MailOrder, MailSortKey, Ranked, SortDirection, importance_rank,
    normalized_addresses, sender_sort_key, sort_text, subject_sort_key,
};
pub use list_page::{
    MailListChanges, MailListEntry, MailListGrouping, MailListPage, MailListReader, MailListSource,
};
pub use order::{Standing, is_drained, will_run};
pub use outbox::{
    ClaimRejection, Confirmation, LeasedPendingOp, MAX_ATTEMPTS, OpRejection, PendingOpClaim,
    PendingOpRow, PendingOpState, retry_delay,
};
pub use place::{MailListRow, MailPlace};
pub use read::{IndexRowCounts, MailSelector, MailboxCounts, StoreRead};
pub use removal::{QueuedRemoval, queued_removal};
pub use replaced::{LeftToDo, is_replaceable, left_after, left_to_do, may_have_gone_out};
pub use schema_status::SchemaStatus;
pub use settle::{
    Recorded, awaits_sync, interrupted_outcome, is_held_when_unknown, is_unproven_send,
    is_withdrawable, record_outcome, settles_on_attempts, stays_listed, unproven_send, was_let_go,
};
pub use source::{MessageBodyStore, MessageSourceCache, SourcesDropped};
pub use store::Store;
pub use watch::{
    ChangedMessages, MAX_NAMED_MESSAGES, MailChangeLog, MailChanged, MailWatcher, MailWatchers,
};
