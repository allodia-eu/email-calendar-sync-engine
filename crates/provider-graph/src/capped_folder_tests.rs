//! A folder with more messages in the sync window than a filtered delta answers with, synced into
//! a store: what the delta left out is stored, and nothing the server holds is removed.

use core::time::Duration;
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex, MutexGuard},
};

use engine_core::{
    error::FailureClass,
    ids::{AccountId, MailboxId},
    sync::{SyncScope, SyncState, SyncWindow},
    time::CalendarDate,
};
use engine_provider::{
    Account, Bridged, Checkpoint, Collected, EmailChunk, FeedTuning, ListedAfter, PassMode,
    Provider, Stopped,
};
use engine_store::{ManualClock, Store, StoreRead, WorkerId};
use engine_sync::{IgnoreCommits, MailSyncReport, StreamTuning, SyncError, sync_mail};
use futures_util::StreamExt;
use store_sqlite::SqliteStore;

use crate::{
    GraphClient, GraphProvider,
    capped_folder_fake::{CAP, Capped, Change, Folder, Order},
};

/// The first instant of the tests' window, 2026-01-01T00:00:00Z.
const FLOOR: i64 = 1_767_225_600;

fn account() -> AccountId {
    AccountId::try_from("acct-1").unwrap()
}

fn window() -> SyncWindow {
    SyncWindow::since(CalendarDate::new(2026, 1, 1).unwrap())
}

/// `count` messages a minute apart from the floor on, `m0` the oldest.
fn a_minute_apart(count: usize) -> Vec<(String, i64)> {
    (0_i64..)
        .take(count)
        .map(|n| (format!("m{n}"), (FLOOR + n * 60) * 1000))
        .collect()
}

/// As [`a_minute_apart`], and beside them more messages in one second than a page can hold.
fn with_a_crowded_second() -> Vec<(String, i64)> {
    let mut messages = a_minute_apart(CAP + 200);
    messages.extend((0..1_100).map(|n| (format!("same{n}"), (FLOOR + 90) * 1000)));
    messages
}

/// A mailbox folder on the server, and the store it is synced into.
struct Synced {
    folder: Arc<Mutex<Folder>>,
    provider: GraphProvider,
    store: SqliteStore<ManualClock>,
}

impl Synced {
    fn new(messages: Vec<(String, i64)>) -> Self {
        let folder = Arc::new(Mutex::new(Folder::new(messages)));
        let transport = Box::new(Capped(Arc::clone(&folder)));
        let client = GraphClient::with_transport(transport, "https://graph.test".to_owned());
        let clock = ManualClock::new("2026-08-01T09:00:00Z".parse().unwrap());
        Self {
            folder,
            provider: GraphProvider::new(client, MailboxId::try_from("folder-inbox").unwrap()),
            store: SqliteStore::open_in_memory(clock).unwrap(),
        }
    }

    fn server(&self) -> MutexGuard<'_, Folder> {
        self.folder.lock().unwrap()
    }

    async fn pass_within(&self, window: SyncWindow) -> MailSyncReport {
        sync_mail(
            core::slice::from_ref(&self.provider),
            &self.store,
            &account(),
            WorkerId::new("w"),
            Duration::from_mins(5),
            StreamTuning::new(500, 0).within(window),
            &IgnoreCommits,
        )
        .await
    }

    async fn pass(&self) -> MailSyncReport {
        let report = self.pass_within(window()).await;
        assert!(report.is_ok(), "{:?}", report.first_error());
        report
    }

    fn scope(&self) -> SyncScope {
        self.provider.email_scope(&account())
    }

    async fn stored(&self) -> BTreeSet<String> {
        let rows = self.store.scope_objects(&self.scope()).await.unwrap();
        rows.into_iter()
            .map(|(key, _)| key.as_str().to_owned())
            .collect()
    }

    async fn cursor(&self) -> Option<SyncState> {
        let stored = self.store.load_sync_state(account(), &self.scope()).await;
        stored.unwrap()
    }

    /// The store holds what the server does.
    async fn assert_whole(&self) {
        let (stored, held) = (self.stored().await, self.server().keys());
        assert_same(&stored, &held);
    }

    /// The chunks of a first listing within `window`.
    async fn chunks(&self, window: SyncWindow) -> Vec<EmailChunk> {
        let account = account();
        let mut stream = (self.provider).stream_email(&account, None, window.into(), 0, 0);
        let mut chunks = Vec::new();
        while let Some(chunk) = stream.next().await {
            chunks.push(chunk.unwrap());
        }
        chunks
    }
}

/// The same ids, without printing thousands of them where they differ.
fn assert_same(ours: &BTreeSet<String>, theirs: &BTreeSet<String>) {
    let differing = ours.symmetric_difference(theirs).count();
    assert_eq!(differing, 0, "ids only one side has");
}

/// The ids of every message `chunks` hand over whole, each handed over once.
fn handed_over(chunks: &[EmailChunk]) -> BTreeSet<String> {
    let messages = || chunks.iter().flat_map(|chunk| &chunk.changed);
    let ids: BTreeSet<_> = messages()
        .map(|message| message.id.key().as_str().to_owned())
        .collect();
    assert_eq!(ids.len(), messages().count(), "a message came twice");
    ids
}

#[tokio::test]
async fn a_first_sync_above_the_cap_stores_every_message_in_the_window() {
    let synced = Synced::new(a_minute_apart(CAP + 200));
    assert_eq!(synced.pass().await.upserted(), CAP + 200);
    synced.assert_whole().await;
}

/// The stored link has expired, so the pass starts over as a listing of the window.
#[tokio::test]
async fn a_resync_above_the_cap_removes_only_what_the_server_deleted() {
    for order in [Order::NewestFirst, Order::Any] {
        let synced = Synced::new(a_minute_apart(CAP + 200));
        synced.pass().await;
        synced.server().delta_order = order;
        synced.server().expire();
        // One among the newest, and one among the oldest.
        synced.server().delete("m5100");
        synced.server().delete("m7");

        assert_eq!(synced.pass().await.tombstoned(), 2, "{order:?}");
        synced.assert_whole().await;
    }
}

#[tokio::test]
async fn a_window_widened_above_the_cap_keeps_what_was_stored_and_adds_the_rest() {
    let synced = Synced::new(a_minute_apart(CAP + 200));
    let later = SyncWindow::since(CalendarDate::new(2026, 1, 3).unwrap());
    assert!(synced.pass_within(later).await.is_ok());
    assert_eq!(synced.stored().await.len(), CAP + 200 - 2 * 24 * 60);
    assert_eq!(synced.pass().await.tombstoned(), 0);
    synced.assert_whole().await;
}

#[tokio::test]
async fn at_the_cap_and_below_it_a_resync_still_removes_what_the_server_deleted() {
    // The number the resync lists: one message less than was stored.
    for listed in [CAP, CAP - 1, 40] {
        let synced = Synced::new(a_minute_apart(listed + 1));
        synced.pass().await;
        synced.server().expire();
        synced.server().delete("m0");
        assert_eq!(synced.pass().await.tombstoned(), 1, "{listed}");
        synced.assert_whole().await;
    }
}

#[tokio::test]
async fn a_window_the_server_emptied_empties_the_store() {
    let synced = Synced::new(a_minute_apart(3));
    synced.pass().await;
    synced.server().messages.clear();
    synced.server().expire();
    assert_eq!(synced.pass().await.tombstoned(), 3);
    assert!(synced.stored().await.is_empty());
}

/// A folder the delta cannot have cut costs no request beyond the delta's own.
#[tokio::test]
async fn only_a_filtered_listing_near_the_cap_is_checked() {
    for (held, checked) in [(4_000, false), (CAP - 1, true), (CAP, true)] {
        let synced = Synced::new(a_minute_apart(held));
        let chunks = synced.chunks(window()).await;
        assert_eq!(synced.server().list_requests() > 0, checked, "{held}");
        assert!(chunks.last().unwrap().is_reconcile_final());
    }
    let synced = Synced::new(a_minute_apart(CAP + 200));
    let whole = synced.chunks(SyncWindow::full()).await;
    assert_eq!(handed_over(&whole).len(), CAP + 200);
    assert_eq!(synced.server().list_requests(), 0, "no filter, no cap");
}

/// A delta longer than the cap was not cut at it, and one cut a page early still is.
#[tokio::test]
async fn the_answers_length_says_whether_the_cap_can_have_cut_it() {
    for (cap, held, checked) in [(usize::MAX, CAP + 1_000, false), (4_608, CAP + 200, true)] {
        let synced = Synced::new(a_minute_apart(held));
        synced.server().cap = cap;
        synced.pass().await;
        synced.server().expire();
        synced.server().delete("m7");
        assert_eq!(synced.pass().await.tombstoned(), 1, "{held}");
        synced.assert_whole().await;
        assert_eq!(synced.server().list_requests() > 0, checked, "{held}");
    }
}

/// The delta link was taken before the listing, so what happens between the two is the listing's
/// or the next delta's to report, and either way comes once.
#[tokio::test]
async fn a_change_between_the_delta_and_the_listing_is_neither_lost_nor_doubled() {
    let changes = [
        Change::Arrives("new", (FLOOR + 6_000 * 60) * 1000),
        // Moved in, with a date among those the delta left out.
        Change::Arrives("moved", (FLOOR + 10) * 1000),
        // Named by the delta, so it stays until the next one reports it.
        Change::Leaves("m5100"),
        // Left out by the delta, and no longer in the whole listing.
        Change::Leaves("m7"),
    ];
    let synced = Synced::new(a_minute_apart(CAP + 200));
    synced.server().before_listing = changes.to_vec();
    let mut listed = handed_over(&synced.chunks(window()).await);
    assert!(listed.remove("m5100"));
    assert_same(&listed, &synced.server().keys());

    let synced = Synced::new(a_minute_apart(CAP + 200));
    synced.pass().await;
    synced.server().expire();
    synced.server().before_listing = changes.to_vec();
    assert_eq!(synced.pass().await.tombstoned(), 1);
    let mut stored = synced.stored().await;
    assert!(stored.remove("m5100"));
    assert_same(&stored, &synced.server().keys());
    synced.pass().await;
    synced.assert_whole().await;
}

/// Every page asks anew by date, so a message destroyed while the window is read moves none past
/// the reader, as it would where a page is asked for by its offset.
#[tokio::test]
async fn a_message_destroyed_between_two_pages_hides_no_other() {
    let synced = Synced::new(a_minute_apart(CAP + 1_500));
    synced.pass().await;
    synced.server().expire();
    synced.server().delete_newest_per_list_page = true;
    synced.pass().await;
    synced.server().delete_newest_per_list_page = false;
    let stored = synced.stored().await;
    let missing = &synced.server().keys() - &stored;
    assert!(missing.is_empty(), "{} removed", missing.len());
    synced.pass().await;
    synced.assert_whole().await;
}

/// Graph writes a date to the second and compares it to the fraction, so the second a page ends in
/// is asked for again, and a message read twice for it is handed over once.
#[tokio::test]
async fn the_second_a_page_ends_in_is_listed_whole_and_handed_over_once() {
    // Enough beyond the cap that pages end among the messages only the listing names.
    for apart in [10, 500, 1_000] {
        let messages = (0_i64..)
            .take(CAP + 1_000)
            .map(|n| (format!("m{n}"), FLOOR * 1000 + n * apart))
            .collect();
        let synced = Synced::new(messages);
        let chunks = synced.chunks(window()).await;
        assert!(
            handed_over(&chunks) == synced.server().keys(),
            "{apart} ms apart"
        );
        assert!(chunks.last().unwrap().is_reconcile_final());
    }
}

/// More messages in one second than a page can hold: nothing gets past them, so the listing is not
/// whole. The pass says so, removes nothing and still moves the cursor on.
#[tokio::test]
async fn a_window_that_cannot_be_listed_whole_removes_nothing() {
    let synced = Synced::new(with_a_crowded_second());
    synced.pass().await;
    let before = synced.stored().await;
    assert!(before.len() > CAP + 200, "what was listed is stored");

    synced.server().expire();
    synced.server().delete("m5100");
    let expired = synced.cursor().await;
    assert_eq!(synced.pass().await.tombstoned(), 0);
    assert!(synced.stored().await.is_superset(&before));
    assert_ne!(synced.cursor().await, expired);

    let chunks = synced.chunks(window()).await;
    let last = chunks.last().unwrap();
    assert_eq!(last.mode, PassMode::Additive);
    assert_eq!(last.unproven(), Some(ListedAfter::NoCheckpoint));
    assert!(last.is_cut_short(), "it does not speak for the rest");
    assert!(!chunks.iter().any(EmailChunk::is_reconcile_final));
}

#[tokio::test]
async fn a_listing_out_of_order_removes_nothing() {
    let synced = Synced::new(a_minute_apart(CAP + 200));
    synced.pass().await;
    synced.server().expire();
    synced.server().list_order = Order::Any;
    assert_eq!(synced.pass().await.tombstoned(), 0);
    synced.assert_whole().await;
}

/// The pass fails with its cursor where it was, so the next one lists the window again.
#[tokio::test]
async fn a_listing_that_fails_fails_the_pass_and_removes_nothing() {
    let synced = Synced::new(a_minute_apart(CAP + 200));
    synced.pass().await;
    synced.server().expire();
    synced.server().fail_lists = true;
    let before = synced.cursor().await;
    let failed = synced.pass_within(window()).await;
    let Some(SyncError::Provider(error)) = failed.first_error() else {
        panic!("the pass fails on what the provider said")
    };
    assert_eq!(error.class(), FailureClass::Retryable);
    assert_eq!(synced.cursor().await, before);
    synced.assert_whole().await;

    synced.server().fail_lists = false;
    synced.server().delete("m7");
    assert_eq!(synced.pass().await.tombstoned(), 1);
    synced.assert_whole().await;
}

/// A host reading the folder as a feed is told of a listing, whether the window was read whole or
/// not.
#[tokio::test]
async fn a_feed_reads_either_ending_as_a_listing() {
    for messages in [a_minute_apart(CAP + 200), with_a_crowded_second()] {
        let synced = Synced::new(messages);
        let stale = synced.server().link();
        synced.server().expire();
        let bridged = Bridged::new(synced.provider, account());
        let feed = bridged.mail_feed().unwrap();
        let scope = feed.scopes().remove(0);
        let from = Checkpoint::new(scope.clone(), SyncState::new(stale));
        let tuning = FeedTuning::default();
        let read = Collected::read(feed, &scope, Some(&from), window().into(), tuning).await;
        let Ok(Collected::Unfinished(part)) = read else {
            panic!("a listing proves nothing finished")
        };
        assert_eq!(part.why(), Stopped::Listed(ListedAfter::LostCheckpoint));
    }
}
