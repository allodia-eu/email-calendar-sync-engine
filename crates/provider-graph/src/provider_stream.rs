//! The message pass of a [`GraphProvider`] as the chunks a store applies.

use engine_core::sync::{MailboxWindows, SyncState};
use engine_provider::{EmailChunk, EmailStream, ListedAfter, PassMode, SyncKind, split_page};
use futures_util::StreamExt;

use super::GraphProvider;
use crate::{
    mail_pass::{self, Asked, DeltaEnd, End, Step},
    readable::Unreadable,
};

/// The pass `cursor` calls for over the bound folder.
pub(super) fn email<'a>(
    provider: &'a GraphProvider,
    cursor: Option<&'a SyncState>,
    window: &MailboxWindows,
    fetch_batch: usize,
    chunk_size: usize,
) -> EmailStream<'a> {
    // A sync-depth window bounds a snapshot via a `receivedDateTime` `$filter`. A
    // delta cannot carry one (the `deltaLink` is opaque), so a message moved into the
    // folder is reported however old it is; the engine drops it on apply
    // (`SyncWindow::admits`), which is where the delta's bound holds for every adapter.
    // The snapshot's bound is this `$filter`, and is not re-checked there. The bound folder
    // fetches under its own window.
    let asked = Asked {
        folder: &provider.folder,
        cursor,
        floor: window.window_for(&provider.folder).floor(),
        fetch_batch,
        // The store has no place to say that a message is missing, so a cursor stored past one
        // would lose it for good.
        unreadable: Unreadable::Fails,
    };
    // A listing in a cursor's place lost what was deleted since.
    let after = match cursor {
        Some(_) => ListedAfter::LostCheckpoint,
        None => ListedAfter::NoCheckpoint,
    };
    let mut steps = mail_pass::steps(provider, asked);
    Box::pin(async_stream::try_stream! {
        // Each Graph page is fetched whole over HTTP and re-chunked for incremental
        // commit; intermediate chunks hold the cursor and a final marker advances it
        // (a delta is not cheaply resumable mid-pass).
        while let Some(step) = steps.next().await {
            let end = match step? {
                Step::Changes { kind, changes: page } => {
                    // A snapshot (first sync) reconciles, and its present set tombstones absent
                    // rows; a delta is additive.
                    let mode = match kind {
                        SyncKind::Snapshot => PassMode::Reconcile,
                        SyncKind::Delta => PassMode::Additive,
                    };
                    for chunk in split_page(
                        mode,
                        page.changed,
                        page.patched,
                        page.removed,
                        page.present,
                        page.total,
                        chunk_size,
                    ) {
                        yield chunk;
                    }
                    continue;
                }
                Step::End(end) => end,
            };
            // The final marker carries the cursor and, for reconcile, tombstones against the
            // present set. A snapshot can be behind (graph.md, "What a snapshot does not prove").
            // One that is not whole ends additive, so nothing is removed, and cut short, so it
            // says nothing of the messages it did not name. So does a delta the server's cap may
            // have cut: its new link is past whatever was left out.
            yield match end {
                End::Delta { to, end: DeltaEnd::NewLink | DeltaEnd::NoLink } => {
                    EmailChunk::additive(Vec::new(), Vec::new(), None, to)
                }
                End::Listing { to, whole: true, .. } => {
                    EmailChunk::reconcile_last(Vec::new(), Vec::new(), None, to)
                        .with_unproven(after)
                }
                End::Delta { to, end: DeltaEnd::MaybeCut }
                | End::Listing { to, whole: false, .. } => {
                    EmailChunk::additive(Vec::new(), Vec::new(), None, to)
                        .with_unproven(after)
                        .with_cut_short()
                }
            };
        }
    })
}
