//! The message pass of a [`GraphProvider`]: a folder's `messages/delta`, page by page.

use std::collections::HashSet;

use engine_core::sync::{MailboxWindows, SyncState};
use engine_provider::{
    EmailChunk, EmailStream, ListedAfter, PageToken, PassMode, SyncKind, split_page,
};

use super::GraphProvider;
use crate::{
    delta_link,
    fetch::{
        self,
        window::{Rest, WindowListing, may_be_capped},
    },
    mail_cursor,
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
    let floor = window.window_for(&provider.folder).floor();
    let reading = fetch::Reading {
        detail: provider.detail,
        names: provider.categories.names(),
    };
    Box::pin(async_stream::try_stream! {
        // Each Graph page is fetched whole over HTTP and re-chunked for incremental
        // commit; intermediate chunks hold the cursor and a final marker advances it
        // (a delta is not cheaply resumable mid-pass).
        let mut page_token: Option<PageToken> = None;
        let mut mode: Option<PassMode> = None;
        let mut total: Option<usize> = None;
        // What a snapshot under a `$filter` has listed.
        let mut listed = HashSet::new();
        // Taken before the cursor is dropped below: a listing in its place lost what was deleted.
        let after = match cursor {
            Some(_) => ListedAfter::LostCheckpoint,
            None => ListedAfter::NoCheckpoint,
        };
        // Shadowed, so an aged-out deltaLink can be dropped and the pass restarted below. A
        // cursor taken at another detail is dropped here: its link would go on reading the
        // fields it was opened with (`mail_cursor`).
        let mut cursor =
            cursor.filter(|cursor| mail_cursor::link(cursor, provider.detail).is_some());
        let final_cursor = loop {
            let page = match fetch::messages_page(
                &provider.client,
                &provider.folder,
                cursor,
                page_token.as_ref(),
                floor,
                reading,
                fetch_batch,
            )
            .await
            {
                Ok(page) => page,
                // Graph has expired the stored deltaLink, or cannot read it: it cannot
                // produce a delta from that cursor again, ever. Drop it and restart the pass
                // as a full snapshot. Without this the folder is wedged for good: every pass
                // replays the same dead cursor, upserts nothing, and no new mail is delivered
                // again.
                //
                // It restarts the *pass*, not just this one call, and that distinction is
                // load-bearing: `cursor` is what decides each page's `SyncKind`, and a
                // reconciling pass tombstones against the `present` set that *every* page
                // contributes. Re-fetching only this page without the cursor, while later
                // pages still carried it, would leave those pages `Delta`, contributing
                // nothing to `present`, and the reconcile would then tombstone every message
                // they returned. Hence only before the first page is committed; after that
                // the mode is already fixed and a restart would drop what was yielded.
                Err(err)
                    if cursor.is_some()
                        && page_token.is_none()
                        && delta_link::is_refused(&err) =>
                {
                    cursor = None;
                    continue;
                }
                Err(err) => Err(err)?,
            };
            total = total.or(page.total);
            // Decide the pass mode once, from the first page: a snapshot (first sync)
            // reconciles, and its present set tombstones absent rows; a delta is additive.
            let pass_mode = *mode.get_or_insert(match page.kind {
                SyncKind::Snapshot => PassMode::Reconcile,
                SyncKind::Delta => PassMode::Additive,
            });
            let is_last = page.next_page.is_none();
            let next_cursor = page.next_cursor.clone();
            if floor.is_some() {
                listed.extend(page.present.iter().cloned());
            }
            for chunk in split_page(
                pass_mode,
                page.changed,
                page.patched,
                page.removed,
                page.present,
                total,
                chunk_size,
            ) {
                yield chunk;
            }
            if is_last {
                break next_cursor;
            }
            page_token = page.next_page;
        };
        // A listing the cap may have cut proves no message gone. The window is listed again another
        // way: what the delta left out is stored, and only a whole listing reconciles.
        let mut whole = true;
        if let Some(floor) = floor.filter(|_| may_be_capped(listed.len())) {
            let mut window = WindowListing::new(
                &provider.client,
                &provider.folder,
                floor,
                reading,
                fetch::page_size(fetch_batch),
            );
            loop {
                let page = window.next().await?;
                let present = page.messages.iter().map(|m| m.id.key().clone()).collect();
                let left_out = page
                    .messages
                    .into_iter()
                    .filter(|message| listed.insert(message.id.key().clone()))
                    .collect();
                for chunk in split_page(
                    PassMode::Reconcile,
                    left_out,
                    Vec::new(),
                    Vec::new(),
                    present,
                    total,
                    chunk_size,
                ) {
                    yield chunk;
                }
                if page.rest != Rest::More {
                    whole = page.rest == Rest::Nothing;
                    break;
                }
            }
        }
        // The final marker carries the cursor and, for reconcile, tombstones against the present
        // set. A snapshot can be behind (graph.md, "What a snapshot does not prove"). One that is
        // not whole ends additive, so nothing is removed, and cut short, so it says nothing of the
        // messages it did not name.
        yield match mode.unwrap_or(PassMode::Additive) {
            PassMode::Additive => {
                EmailChunk::additive(Vec::new(), Vec::new(), total, final_cursor)
            }
            PassMode::Reconcile if whole => {
                EmailChunk::reconcile_last(Vec::new(), Vec::new(), total, final_cursor)
                    .with_unproven(after)
            }
            PassMode::Reconcile => {
                EmailChunk::additive(Vec::new(), Vec::new(), total, final_cursor)
                    .with_unproven(after)
                    .with_cut_short()
            }
        };
    })
}
