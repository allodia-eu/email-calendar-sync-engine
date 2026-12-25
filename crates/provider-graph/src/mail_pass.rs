//! One pass over a folder's `messages/delta`, page by page, and how it ended: what
//! `stream_email` and the feed (`crate::account`) both read.
//!
//! A pass from a delta link reports changes. A pass without one, or whose link is refused, lists
//! the folder.

use core::pin::Pin;
use std::collections::HashSet;

use engine_core::{
    ids::{MailboxId, ProviderKey},
    sync::SyncState,
    time::CalendarDate,
};
use engine_provider::{FeedChanges, PageToken, SyncKind};
use futures_util::Stream;

use crate::{
    GraphProvider, delta_link,
    error::GraphError,
    fetch::{
        self, ListedPage,
        window::{Listed, WindowCheck, WindowListing},
    },
    mail_cursor,
    readable::{Reading, Unreadable},
};

/// The messages Microsoft documents a delta under a `$filter` to return at most
/// (<https://learn.microsoft.com/en-us/graph/delta-query-messages>).
///
/// A delta link keeps the filter it was opened under and does not show it, and nothing documented
/// exempts its rounds, or marks an answer that was cut. So any round this long may have been.
const FILTERED_DELTA_CAP: usize = 5_000;

/// What a pass is asked.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Asked<'a> {
    pub(crate) folder: &'a MailboxId,
    /// The stored cursor to continue from.
    pub(crate) cursor: Option<&'a SyncState>,
    /// The date a listing starts at. A delta link carries its own.
    pub(crate) floor: Option<CalendarDate>,
    pub(crate) fetch_batch: usize,
    /// What becomes of a message that cannot be read.
    pub(crate) unreadable: Unreadable,
    /// Whether a message that the pass removed and that comes back by a change of its state alone
    /// is read whole ([`Reading::gone`]).
    pub(crate) back_whole: bool,
}

/// One step of a pass.
#[derive(Debug)]
pub(crate) enum Step {
    /// A page's changes. Every page of a pass is of one kind. `standing` holds the messages that
    /// the page named last by an entry that is no `@removed` ([`ListedPage::standing`]).
    Changes {
        kind: SyncKind,
        changes: FeedChanges,
        standing: HashSet<ProviderKey>,
    },
    /// The end; nothing follows it.
    End(End),
}

/// How a pass ended, and the cursor to store.
#[derive(Debug)]
pub(crate) enum End {
    /// The changes since the cursor.
    Delta { to: SyncState, end: DeltaEnd },
    /// The folder, listed. `whole` says that every message in the window was named, as far as
    /// Graph's own answers agree: either may lag behind what the server has accepted. Unless
    /// `linked`, Graph gave no delta link and `to` is a placeholder, which no pass continues.
    Listing {
        to: SyncState,
        whole: bool,
        linked: bool,
    },
}

/// Where a delta ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeltaEnd {
    /// At a new delta link, which Graph documents as the end of the round.
    NewLink,
    /// At a new delta link, after as many entries as a filtered delta returns at most.
    MaybeCut,
    /// At a page with neither a next page nor a delta link. The cursor is the one it began at.
    NoLink,
}

pub(crate) type Steps<'a> = Pin<Box<dyn Stream<Item = Result<Step, GraphError>> + Send + 'a>>;

/// The pass `asked` for, over `provider`'s client and at its detail.
pub(crate) fn steps<'a>(provider: &'a GraphProvider, asked: Asked<'a>) -> Steps<'a> {
    let Asked {
        folder,
        floor,
        fetch_batch,
        back_whole,
        ..
    } = asked;
    let client = provider.client();
    let reading = Reading {
        unreadable: asked.unreadable,
        ..provider.reading()
    };
    Box::pin(async_stream::try_stream! {
        let mut page_token: Option<PageToken> = None;
        // What a listing under a `$filter` has named.
        let mut listed = Listed::default();
        let mut entries = 0;
        // What the pass removed and has not handed on whole since ([`Reading::gone`]).
        let mut gone = HashSet::new();
        // Shadowed, so an aged-out deltaLink can be dropped and the pass restarted below. A
        // cursor taken at another detail is dropped here: its link would go on reading the
        // fields it was opened with (`mail_cursor`).
        let mut cursor =
            (asked.cursor).filter(|cursor| mail_cursor::link(cursor, reading.detail).is_some());
        let (kind, to, linked) = loop {
            let answer = fetch::listed_page(
                client,
                folder,
                cursor,
                page_token.as_ref(),
                floor,
                Reading { gone: back_whole.then_some(&gone), ..reading },
                fetch_batch,
            )
            .await;
            let ListedPage { page, without_id, unreadable, standing, entries: named, linked } =
                match answer {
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
                // they returned. Hence only before the first page is handed on; after that
                // the kind is already fixed and a restart would drop what was yielded.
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
            entries += named;
            if floor.is_some() && page.kind == SyncKind::Snapshot {
                listed.add(&page, without_id);
            }
            if back_whole {
                gone.extend(page.removed.iter().cloned());
                for key in page.changed.iter().map(|message| message.id.key()) {
                    if standing.contains(key) {
                        gone.remove(key);
                    }
                }
            }
            let changes = FeedChanges {
                changed: page.changed,
                patched: page.patched,
                removed: page.removed,
                present: page.present,
                unreadable,
                total: page.total,
            };
            yield Step::Changes { kind: page.kind, changes, standing };
            if page.next_page.is_none() {
                break (page.kind, page.next_cursor, linked);
            }
            page_token = page.next_page;
        };
        if kind == SyncKind::Delta {
            let end = if !linked {
                DeltaEnd::NoLink
            } else if entries >= FILTERED_DELTA_CAP {
                DeltaEnd::MaybeCut
            } else {
                DeltaEnd::NewLink
            };
            yield Step::End(End::Delta { to, end });
            return;
        }
        // A delta under a `$filter` may be cut without saying so, and then proves no message gone.
        // What it left out is read from the plain listing.
        let mut whole = true;
        if let Some(floor) = floor {
            let page_size = fetch::page_size(fetch_batch);
            let listing = WindowListing::new(client, folder, floor, reading, page_size);
            let mut check = WindowCheck::new(listing, listed);
            while let Some(left_out) = check.next().await? {
                let changes = FeedChanges {
                    changed: left_out.messages,
                    present: left_out.present,
                    unreadable: left_out.unreadable,
                    ..FeedChanges::default()
                };
                let standing = HashSet::new();
                yield Step::Changes { kind: SyncKind::Snapshot, changes, standing };
            }
            whole = check.is_whole();
        }
        yield Step::End(End::Listing { to, whole, linked });
    })
}
