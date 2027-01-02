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
    SweepReport, SyncApplied, TzdataVersion, UnreadableNote,
};
pub use contact::{
    CachedContactPhoto, ContactPhotoCache, ContactPhotoFile, ContactSourceAvailability,
    ContactSourceSnapshot, ContactStore, PhotoCacheTtl,
};
pub use error::{Result, StoreError};
pub use label_rewrite::LabelRewrite;
pub use lease::{
    BuildId, Clock, FenceToken, LeaseRequest, ManualClock, OpLease, SyncClaim, SyncLease, WorkerId,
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

/// The version of the engine's **normalization** — how providers decode wire data and
/// how `engine-core` projects it (subject charset decoding, header parsing, address
/// flattening, occurrence expansion, …). The store is a re-derivable cache of normalized
/// data, so when this logic changes, already-synced objects hold the *old* normalization
/// and an incremental delta sync will not refresh them. A backend stamps this version and,
/// on open, clears its sync cursors when it differs — forcing the next sync to re-snapshot
/// and re-normalize everything (`store-and-sync.md`).
///
/// **Bump it** whenever a change alters the bytes-to-object mapping in any provider or in
/// `engine-core`'s projection (e.g. the Windows-1252 subject fix), so existing stores
/// re-sync. A pure additive feature that does not change existing objects need not bump it, nor
/// does learning to read an item the adapter named as unreadable before: a store opened by a new
/// [`BuildId`] reads that item's scope afresh by itself.
///
/// History:
/// - `2`: the mail FTS `body` now folds in sender/recipient address text, and FTS terms are
///   prefix-matched; existing stores re-project to populate the new text.
/// - `3`: a message's thread id moved from `thread_id` to `thread`, which records whether the
///   provider assigned the id or the engine derived it (`threading.md`); a stored message
///   deserializes with no thread until the re-snapshot restores the provider's id.
/// - `4`: a Google **or Graph** event's `participants` no longer holds the organizer twice — the
///   `organizer` object merges into that person's `attendees[]` entry, one participant per address
///   with the roles unioned (`calendar-semantics.md`). A stored event keeps the duplicate pair,
///   whose synthesized `accepted` masks the participation status the account actually answered
///   (Google) or contradicts it with a placeholder `needs-action` (Graph), until the re-snapshot
///   re-projects it.
/// - `5`: a Graph event's `uid` is the iCalendar `UID` the organizer assigned, read from `uid`
///   rather than from `iCalUId` — Exchange's `PidLidGlobalObjectId` re-encoding of it, which wraps
///   an outside `UID` in a structure of its own (`graph.md`). A stored event keeps the re-encoding,
///   so a meeting organized outside Exchange carries one identity in the iMIP message that
///   announced it and another in the calendar that filed it, and scheduling reconciliation keying
///   on that value (RFC 5546 §2.1.5) matches neither, until the re-snapshot re-reads it.
/// - `6`: a mailbox carries the caller's [`MailboxAccess`](engine_core::mail::MailboxAccess), read
///   from JMAP `myRights` and the IMAP `MYRIGHTS` letters. A stored mailbox holds no rights and
///   loads as the `owner()` default — writable, deletable, renamable — which is wrong for every
///   folder whose owner granted less, such as each folder of a store shared read-only. A JMAP
///   folder list is a delta, so an unchanged mailbox would keep the default indefinitely; the
///   re-snapshot is what makes each one say what it really allows.
/// - `7`: an event's conference links became [`Conference`](engine_core::calendar::Conference)s:
///   one meeting with every way in it offers, the service it runs on and how it came to be on the
///   event, where the projection held bare join links. Google's dial-in numbers, codes and notes
///   and Graph's dial-in numbers and conference ID were not read at all, and an iCalendar
///   parameter's RFC 6868 escapes were not decoded. A stored event loads with no conferences until
///   the re-snapshot re-projects it.
/// - `8`: an event's meetings are also read from where no conference field holds them: the vendor
///   properties Google's and Microsoft's invitations carry, a location, and a meeting link in the
///   description. Graph's stand-in location for an online meeting ("Microsoft Teams Meeting") is no
///   longer a location. A stored event keeps the conferences it had until the re-snapshot
///   re-projects it.
/// - `9`: a detected meeting takes the fullest link any place writes for it, so a location's bare
///   Zoom link gives way to the description's one with its passcode.
/// - `10`: a link written inside another (Google Calendar's `google.com/url?q=` wrapper) is no
///   meeting of its own, and a Teams link is a meeting only under `/meet/` or `/l/meetup-join/`, so
///   an add-in's invitation no longer reads as two meetings.
/// - `11`: the re-sync a version change asks for reaches every calendar. Earlier changes cleared
///   the cursors and kept each calendar's collection tag, so a CalDAV calendar whose tag had not
///   moved was skipped as unchanged and kept the projection of whichever version first read it.
/// - `12`: a Gmail message's inbox category (`CATEGORY_*`), `CHAT` and superstar labels are no
///   longer memberships, nor mailboxes in the label list. The label list drops them on its next
///   read; a stored message keeps them as places until the re-snapshot re-reads it.
/// - `13`: a Graph event's description is its whole body, read as text, where an HTML body gave
///   only `bodyPreview`, cut at 255 characters. A notes edit written back from the preview lost the
///   rest and, on a Teams meeting, the meeting. A stored event keeps the preview until the
///   re-snapshot re-reads it.
/// - `14`: a Graph online meeting reads as removable: Exchange takes it off an event whose body is
///   written without Teams' block. A stored one keeps `removable: false` until the re-snapshot
///   re-reads it.
/// - `15`: a JMAP calendar carries the caller's
///   [`CalendarAccess`](engine_core::calendar::CalendarAccess), read from its `myRights`, where
///   every JMAP calendar claimed `owner()`. A calendar shared read-only — in the user's own account
///   or in another store bound to — said it could be written, deleted and shared. The JMAP calendar
///   list is a delta, so an unchanged calendar would keep the default indefinitely; the re-snapshot
///   is what makes each one say what it really allows.
/// - `16`: a message carries the importance its sender stated
///   ([`Importance`](engine_core::mail::Importance)), read from `Importance` and `X-Priority` and
///   from Graph's `importance`. A stored message reads as normal until the re-snapshot re-reads it;
///   a Graph delta link carries the `$select` it was minted with, so only a fresh snapshot asks for
///   the property at all.
/// - `17`: a message read over IMAP says when it was sent
///   ([`Message::sent_at`](engine_core::mail::Message::sent_at)), read from the `Date` header
///   ENVELOPE carries, as every other transport already did. A stored IMAP message has no sent
///   instant until the re-snapshot re-reads it, and the recipients observed on it then gain the
///   instant they were last written to.
/// - `18`: a contact's `uid` holds only a real vCard `UID` or JSContact `uid`
///   ([`ContactCard::uid`](engine_core::contact::ContactCard::uid)). A Google People card held its
///   resource name there and a Graph contact a `urn:microsoft:graph:` made of its id; both now hold
///   none. A stored card keeps the provider id posing as a UID (it loads as a valid one), and both
///   sources are read by token or delta, so an unchanged card would keep it indefinitely; the
///   re-snapshot re-reads every card without it.
/// - `19`: a calendar's [`is_visible`](engine_core::calendar::Calendar::is_visible) is an
///   `Option<bool>`: `Some` where the provider reports it (JMAP `isVisible`, Google `selected` and
///   `hidden`), `None` where it does not (Graph, CalDAV). A stored calendar's `true` loads as
///   `Some(true)`, so every stored Graph and CalDAV calendar would claim it was reported shown, and
///   the JMAP calendar list is a delta that never re-reads an unchanged calendar; the re-snapshot
///   rewrites each one.
/// - `20`: an event carries its reminders
///   ([`Event::alerts`](engine_core::calendar::Event::alerts)), read from iCalendar `VALARM`s and
///   Graph's `isReminderOn`, and a Graph event its importance as a priority; an overridden
///   occurrence carries its own parties, free/busy, privacy, priority, categories and reminders,
///   from a `RECURRENCE-ID` component and a Graph exception alike; an iCalendar participant its
///   `CUTYPE`; and a series read from iCalendar ends at the wall clock its UTC `UNTIL` is in the
///   series' zone (Google's `RRULE`s too, read through the same function); an override restates its
///   instance, so one without `VALARM`, `ATTENDEE`, `CLASS`, `PRIORITY` or `CATEGORIES` reads as
///   having none; a Graph reminder after the start or in part minutes is read, and a Graph series
///   in a legacy custom zone is kept in that zone (unexpandable); and a calendar carries its
///   [`provenance`](engine_core::calendar::Calendar::provenance). A stored event or calendar lacks
///   these until the re-snapshot re-reads it.
/// - `21`: a Graph contact carries every field of Graph's `contact` (nickname, instant messaging,
///   the people it names, profession, timestamps, and the Outlook fields kept as `vCardProps`), and
///   its home page is a link in the `work` context; a CardDAV card carries every property the model
///   has a field for (`IMPP`, `RELATED`, `LANG`, `KEY`, the calendar and directory URIs, an
///   address's label and country code, phone features by their JSContact names, dates in the
///   model's form), with the rest in `vCardProps`. A stored card keeps the older reading until the
///   re-snapshot re-reads it.
/// - `22`: a timed Graph event is stored in the zone it was authored in (`originalStartTimeZone`),
///   as the same instants, when the bundled tzdb places that zone, rather than in the zone the sync
///   read it in. A stored non-recurring event keeps the display zone's name until the re-snapshot
///   re-reads it.
/// - `23`: a Graph message carries the person's own categories
///   ([`Message::categories`](engine_core::mail::Message::categories)), where only a category a
///   host registered a name for was read, as a keyword. A stored message has none until the
///   re-snapshot re-reads it. A Gmail user label is a
///   [`MailboxKind::Label`](engine_core::mail::MailboxKind::Label) mailbox; a stored mailbox is a
///   folder until then.
pub const NORMALIZER_VERSION: u32 = 23;
