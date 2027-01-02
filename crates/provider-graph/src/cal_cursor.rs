//! A calendar's delta cursor: Graph's `@odata.deltaLink`, and the reading of its events the pass
//! that took it did.
//!
//! The events a delta changes are stored beside the ones the snapshot read, so a stored event
//! read an older way stays so until a snapshot replaces it. A cursor says which reading took
//! it: [`READING`] before its link. A cursor with no mark is from a build that read a series in
//! a zone Graph will not name another way ([`crate::cal_utc`]), so it is not followed and the
//! scope starts over as a snapshot, which re-reads every event. A later change to how an event is
//! read needs no other mark: it raises `SyncScope::reader_version`.

use engine_core::sync::SyncState;

use crate::delta_link::delta_link;

/// The mark of the current reading. A URL has no space, so no delta link starts with it.
const READING: &str = "utc-series ";

/// The cursor for `delta_link`, Graph's link taken by this reading.
pub(crate) fn taken(delta_link: &str) -> SyncState {
    SyncState::new(format!("{READING}{delta_link}"))
}

/// The delta link `cursor` holds, if this reading took it; `None` for an older cursor, or one that
/// holds no link.
pub(crate) fn link(cursor: &SyncState) -> Option<&str> {
    delta_link(cursor.as_str().strip_prefix(READING)?)
}
