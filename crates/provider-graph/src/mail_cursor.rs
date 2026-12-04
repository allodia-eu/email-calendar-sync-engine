//! A mail folder's delta cursor: Graph's `@odata.deltaLink`, and the [`MessageDetail`] its
//! pages were selected at.
//!
//! A delta link keeps the `$select` it was opened with, and does not show it. A listing that
//! followed a link opened at another detail would hand its host messages read at that detail,
//! so the cursor says which detail opened it. A full-detail cursor is the delta link itself, as
//! cursors were before the detail existed; any other detail puts its mark before the link.

use engine_core::sync::SyncState;
use engine_provider::MessageDetail;

/// The mark an identity listing's cursor starts with. A URL has no space, so no delta link
/// starts with it.
const IDENTITY: &str = "identity ";

/// The mark a cursor taken at `detail` starts with: none at full detail.
fn mark(detail: MessageDetail) -> &'static str {
    match detail {
        MessageDetail::Identity => IDENTITY,
        // `Full`, and a detail added later that this adapter reads as `Full`
        // ([`message_select`](crate::normalize::message_select)).
        _ => "",
    }
}

/// The cursor for `delta_link`, Graph's link for a listing at `detail`.
pub(crate) fn taken(delta_link: &str, detail: MessageDetail) -> SyncState {
    SyncState::new(format!("{}{delta_link}", mark(detail)))
}

/// The delta link `cursor` holds, if a listing at `detail` took it; `None` for a cursor taken at
/// another detail, which only a new snapshot can replace.
pub(crate) fn link(cursor: &SyncState, detail: MessageDetail) -> Option<&str> {
    let (marked, link) = match cursor.as_str().strip_prefix(IDENTITY) {
        Some(link) => (IDENTITY, link),
        None => ("", cursor.as_str()),
    };
    (marked == mark(detail)).then_some(link)
}
