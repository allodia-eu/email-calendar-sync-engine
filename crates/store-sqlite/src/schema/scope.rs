//! Schema steps that add a column to `sync_scope`: facts about what one scope's rows currently
//! are, written under that scope's lease. v6, the expansion window; v19, the collection tag;
//! v23, the fetch window; v25, the tzdata release of the expansion window; v30, the reader version
//! of the cursor. v26 adds no column: it is the scope-keyed rewrite of DAV hrefs, which lives
//! beside them.

/// Migration v6: the per-scope **expansion window** — the horizon an event scope's
/// occurrence rows are materialized over, and the zone they were resolved through.
///
/// Nullable, and only ever set for event scopes: the rows were always *relative to* a
/// window, but the window itself was implicit, so a pass that re-derived one changed event
/// over whatever horizon its caller happened to hold deleted that event's rows outside it
/// and re-materialized only its own — silently dropping occurrences the host had already
/// expanded. Recording it lets a sync (and a post-write reconcile) re-expand a changed
/// event over the window the store actually holds.
pub(crate) const V6: &str = "\
ALTER TABLE sync_scope ADD COLUMN horizon_start TEXT;
ALTER TABLE sync_scope ADD COLUMN horizon_end   TEXT;
ALTER TABLE sync_scope ADD COLUMN expansion_zone TEXT;
";

/// Migration v19: the per-scope **collection tag**, the listing's marker for a collection's
/// contents (`CollectionTag`) as it stood when the scope's cursor was recorded.
///
/// Nullable, and set only for scopes whose listing carries one (CalDAV calendars). A pass that
/// finds the listing's tag equal to this one skips the collection without asking it anything.
pub(crate) const V19: &str = "\
ALTER TABLE sync_scope ADD COLUMN collection_tag TEXT;
";

/// Migration v23: the per-scope **fetch window**, the date range a windowed event scope's cursor
/// was opened over (`ApplyBatch::fetch_window`).
///
/// Nullable, and set only for the event scopes of a transport that fetches a calendar inside a
/// window (Graph's `calendarView`, Google's `timeMin`/`timeMax`). A host asking for a range inside
/// it is answered from the store; one reaching past it reopens the cursor over the union.
pub(crate) const V23: &str = "\
ALTER TABLE sync_scope ADD COLUMN fetch_start TEXT;
ALTER TABLE sync_scope ADD COLUMN fetch_end   TEXT;
";

/// Migration v25: the tzdata release an event scope's **expansion window** was expanded under
/// (`ExpansionWindow::tzdata`).
///
/// A new release can move an instant while the horizon and zone stay put, and the window was
/// the only thing that said whether a scope needed re-expanding, so a build on a new release
/// found every scope "already expanded" and kept the old instants. Nullable: a window recorded
/// before this step reads back with an empty release, which no build carries, so the next
/// expansion redoes the scope once and records the release it used.
pub(crate) const V25: &str = "\
ALTER TABLE sync_scope ADD COLUMN expansion_tzdata TEXT;
";

/// Migration v26: one canonical spelling for every CalDAV and CardDAV href.
///
/// No DDL: the step rewrites keys and payloads in place, in the same transaction as the version
/// bump ([`crate::dav_rekey`]).
pub(crate) const V26: &str = "";

/// Migration v30: the **reader version** that recorded each scope's cursor
/// (`SyncScope::reader_version`).
///
/// Before this step one number in `meta` stood for every reader. A store at the last of them, 23,
/// holds what version 1 of each reader reads, so its cursors are marked with that and nothing is
/// read again. Any other store holds an older reading somewhere: its cursors keep no version, which
/// no reader has, and each scope is read again once. That number was all `meta` held, so the table
/// goes.
pub(crate) const V30: &str = "\
ALTER TABLE sync_scope ADD COLUMN reader_version INTEGER;

UPDATE sync_scope SET reader_version = 1
 WHERE EXISTS (SELECT 1 FROM meta WHERE key = 'normalizer_version' AND value = '23');

DROP TABLE meta;
";
