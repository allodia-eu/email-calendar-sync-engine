//! A folder with more messages in the sync window than a filtered delta answers with, synced into
//! a store: what the delta left out is stored, and nothing the server holds is removed.

use core::time::Duration;
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex, MutexGuard},
};

use engine_core::{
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

/// `count` messages an hour apart from the floor on, `m0` the oldest.
fn hourly(count: usize) -> Vec<(String, i64)> {
    (0_i64..)
        .take(count)
        .map(|n| (format!("m{n}"), (FLOOR + n * 3_600) * 1000))
        .collect()
}

/// As [`hourly`], and among the oldest more messages in one second than a page can hold.
fn with_a_crowded_second(count: usize) -> Vec<(String, i64)> {
    let mut messages = hourly(count);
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
            StreamTuning::new(20, 0).within(window),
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
        self.chunks_by(20, window).await
    }

    async fn chunks_by(&self, batch: usize, window: SyncWindow) -> Vec<EmailChunk> {
        let account = account();
        let mut stream = (self.provider).stream_email(&account, None, window.into(), batch, 0);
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
    let synced = Synced::new(hourly(CAP + 30));
    assert_eq!(synced.pass().await.upserted(), CAP + 30);
    synced.assert_whole().await;
}

/// The stored link has expired, so the pass starts over as a listing of the window.
#[tokio::test]
async fn a_resync_above_the_cap_removes_only_what_the_server_deleted() {
    for order in [Order::NewestFirst, Order::Any] {
        let synced = Synced::new(hourly(CAP + 30));
        synced.pass().await;
        synced.server().delta_order = order;
        synced.server().expire();
        // One among the newest, and one among the oldest.
        synced.server().delete("m75");
        synced.server().delete("m7");

        assert_eq!(synced.pass().await.tombstoned(), 2, "{order:?}");
        synced.assert_whole().await;
    }
}

/// The numbers Microsoft documents: 5,000 listed of 5,200.
#[tokio::test]
async fn a_delta_cut_at_five_thousand_is_completed() {
    let synced = Synced::new(hourly(5_200));
    synced.server().cap = 5_000;
    let chunks = synced.chunks_by(0, window()).await;
    assert_same(&handed_over(&chunks), &synced.server().keys());
    let present: BTreeSet<_> = chunks.iter().flat_map(|chunk| &chunk.present).collect();
    assert_eq!(present.len(), 5_200, "what a store reconciles against");
    assert!(chunks.last().unwrap().is_reconcile_final());
}

#[tokio::test]
async fn a_window_widened_above_the_cap_keeps_what_was_stored_and_adds_the_rest() {
    let synced = Synced::new(hourly(CAP + 30));
    let later = SyncWindow::since(CalendarDate::new(2026, 1, 3).unwrap());
    assert!(synced.pass_within(later).await.is_ok());
    assert_eq!(synced.stored().await.len(), CAP + 30 - 48);
    assert_eq!(synced.pass().await.tombstoned(), 0);
    synced.assert_whole().await;
}

#[tokio::test]
async fn at_the_cap_and_below_it_a_resync_still_removes_what_the_server_deleted() {
    // The number the resync lists: one message less than was stored.
    for listed in [CAP, CAP - 1, 4] {
        let synced = Synced::new(hourly(listed + 1));
        synced.pass().await;
        synced.server().expire();
        synced.server().delete("m0");
        assert_eq!(synced.pass().await.tombstoned(), 1, "{listed}");
        synced.assert_whole().await;
    }
}

#[tokio::test]
async fn a_window_the_server_emptied_empties_the_store() {
    let synced = Synced::new(hourly(3));
    synced.pass().await;
    synced.server().messages.clear();
    synced.server().expire();
    assert_eq!(synced.pass().await.tombstoned(), 3);
    assert!(synced.stored().await.is_empty());
}

/// The count says whether the delta was cut, wherever that happens. An answer that was not is not
/// read a second time, and a listing with no filter is not even counted.
#[tokio::test]
async fn only_a_delta_that_listed_less_than_the_count_is_followed_by_a_listing() {
    for (cap, held, read_again) in [
        (CAP, CAP - 1, false),
        (CAP, CAP, false),
        (CAP, CAP + 1, true),
        (3, 9, true),
        (usize::MAX, CAP + 30, false),
    ] {
        let synced = Synced::new(hourly(held));
        synced.server().cap = cap;
        let chunks = synced.chunks(window()).await;
        assert_same(&handed_over(&chunks), &synced.server().keys());
        assert!(chunks.last().unwrap().is_reconcile_final());
        let lists = synced.server().list_requests();
        assert_eq!(lists > 0, read_again, "{held} under a cap of {cap}");
    }
    let synced = Synced::new(hourly(CAP + 30));
    synced.server().fail_counts = Some(503);
    let whole = synced.chunks(SyncWindow::full()).await;
    assert_eq!(handed_over(&whole).len(), CAP + 30);
}

/// Changes between the delta and what follows it. The delta link was taken before them, so each is
/// the listing's or the next delta's to report, and either way comes once.
#[tokio::test]
async fn a_change_between_the_delta_and_the_listing_is_neither_lost_nor_doubled() {
    let changes = [
        Change::Arrives("new", (FLOOR + 90 * 3_600) * 1000),
        // Moved in, with a date among those the delta left out.
        Change::Arrives("moved", (FLOOR + 10) * 1000),
        // Named by the delta, so it stays until the next one reports it.
        Change::Leaves("m75"),
        // Left out by the delta, and no longer in the whole listing.
        Change::Leaves("m7"),
    ];
    for counted in [false, true] {
        let change = |folder: &mut Folder| {
            let when = if counted {
                &mut folder.before_listing
            } else {
                &mut folder.before_count
            };
            *when = changes.to_vec();
        };
        let synced = Synced::new(hourly(CAP + 30));
        change(&mut synced.server());
        let mut listed = handed_over(&synced.chunks(window()).await);
        assert!(listed.remove("m75"));
        assert_same(&listed, &synced.server().keys());

        let synced = Synced::new(hourly(CAP + 30));
        synced.pass().await;
        synced.server().expire();
        change(&mut synced.server());
        assert_eq!(synced.pass().await.tombstoned(), 1);
        let mut stored = synced.stored().await;
        assert!(stored.remove("m75"));
        assert_same(&stored, &synced.server().keys());
        synced.pass().await;
        synced.assert_whole().await;
    }
}

/// Every page asks anew by date, so a message destroyed while the window is read moves none past
/// the reader, as it would where a page is asked for by its offset.
#[tokio::test]
async fn a_message_destroyed_between_two_pages_hides_no_other() {
    let synced = Synced::new(hourly(CAP + 100));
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
    for apart in [100, 500, 1_000] {
        let messages = (0_i64..)
            .take(CAP + 100)
            .map(|n| (format!("m{n}"), FLOOR * 1000 + n * apart))
            .collect();
        let synced = Synced::new(messages);
        let chunks = synced.chunks(window()).await;
        assert_same(&handed_over(&chunks), &synced.server().keys());
        assert!(chunks.last().unwrap().is_reconcile_final());
    }
}

/// The last chunk of a pass that could not prove its listing whole: nothing is removed by it, and
/// it does not speak for the messages it did not name.
fn assert_unproven(chunks: &[EmailChunk]) {
    let last = chunks.last().unwrap();
    assert_eq!(last.mode, PassMode::Additive);
    assert_eq!(last.unproven(), Some(ListedAfter::NoCheckpoint));
    assert!(last.is_cut_short());
    assert!(!chunks.iter().any(EmailChunk::is_reconcile_final));
}

/// More messages in one second than a page can hold, with older mail behind them: no date leads
/// past them. The rest is still fetched, by the server's own links, and nothing is removed.
#[tokio::test]
async fn a_cut_delta_over_a_crowded_second_fetches_everything_and_removes_nothing() {
    let synced = Synced::new(with_a_crowded_second(CAP + 30));
    synced.pass().await;
    synced.assert_whole().await;

    synced.server().expire();
    synced.server().delete("m75");
    let expired = synced.cursor().await;
    assert_eq!(synced.pass().await.tombstoned(), 0);
    assert_ne!(synced.cursor().await, expired);
    assert_unproven(&synced.chunks(window()).await);
}

#[tokio::test]
async fn an_uncut_delta_over_a_crowded_second_reconciles() {
    let synced = Synced::new(with_a_crowded_second(CAP + 30));
    synced.server().cap = usize::MAX;
    synced.pass().await;
    synced.server().expire();
    synced.server().delete("m7");
    assert_eq!(synced.pass().await.tombstoned(), 1);
    synced.assert_whole().await;
    assert_eq!(synced.server().list_requests(), 0);
}

#[tokio::test]
async fn a_listing_out_of_order_fetches_everything_and_removes_nothing() {
    let synced = Synced::new(hourly(1_100));
    synced.server().list_order = Order::Any;
    synced.pass().await;
    synced.assert_whole().await;
    synced.server().expire();
    synced.server().delete("m7");
    assert_eq!(synced.pass().await.tombstoned(), 0);
    assert_unproven(&synced.chunks(window()).await);
}

/// The calendar items and contacts of a folder, which the delta names and the count leaves out.
#[tokio::test]
async fn items_that_are_no_mail_neither_hide_a_cut_nor_cost_a_listing() {
    let with_items = |count: usize| {
        let mut messages = hourly(count);
        messages.extend((0..9).map(|n| (format!("item{n}"), (FLOOR + 500 * 3_600 + n) * 1000)));
        messages
    };
    let uncut = Synced::new(with_items(20));
    uncut.pass().await;
    uncut.server().expire();
    uncut.server().delete("m7");
    uncut.server().delete("item3");
    assert_eq!(uncut.pass().await.tombstoned(), 2);
    uncut.assert_whole().await;
    assert_eq!(uncut.server().list_requests(), 0);

    // Fewer messages left out than there are items, which a bare comparison would not see.
    let cut = Synced::new(with_items(CAP - 4));
    cut.pass().await;
    cut.assert_whole().await;
    // Older items may have been left out as well, and nothing lists those.
    assert_unproven(&cut.chunks(window()).await);
}

/// Mail that is deleted while the pass runs makes the count smaller, and may not hide what the
/// delta left out: here ten messages are deleted and three were left out.
#[tokio::test]
async fn a_count_below_what_the_delta_listed_is_no_proof_either() {
    let leaving = [
        "m43", "m44", "m45", "m46", "m47", "m48", "m49", "m50", "m51", "m52",
    ];
    let synced = Synced::new(hourly(CAP + 3));
    synced.pass().await;
    synced.server().expire();
    synced.server().before_count = leaving.map(Change::Leaves).to_vec();
    assert_eq!(synced.pass().await.tombstoned(), 0);
    let stored = synced.stored().await;
    let missing = &synced.server().keys() - &stored;
    assert!(missing.is_empty(), "{} removed", missing.len());
    assert_eq!(synced.pass().await.tombstoned(), 10);
    synced.assert_whole().await;
}

/// A later page of a delta takes back what an earlier one named. Counted all the same, the two
/// taken back would stand for the two the delta left out.
#[tokio::test]
async fn a_message_the_delta_takes_back_is_not_counted_as_listed() {
    let synced = Synced::new(hourly(CAP + 2));
    synced.pass().await;
    synced.server().expire();
    synced.server().before_second_round = vec![Change::Leaves("m51"), Change::Leaves("m50")];
    assert_eq!(synced.pass().await.tombstoned(), 2);
    synced.assert_whole().await;
    assert!(synced.server().list_requests() > 0);
}

/// A message taken back and then named again on one page is listed: nothing is missing from the
/// window, so it is not read a second time, and only what the server deleted is removed.
#[tokio::test]
async fn a_message_a_page_takes_back_and_names_again_is_listed() {
    let synced = Synced::new(hourly(30));
    synced.pass().await;
    synced.server().expire();
    synced.server().delete("m3");
    let again = (FLOOR + 29 * 3_600) * 1000;
    synced.server().before_second_round =
        vec![Change::Leaves("m29"), Change::Arrives("m29", again)];
    assert_eq!(synced.pass().await.tombstoned(), 1);
    synced.assert_whole().await;
    assert_eq!(synced.server().list_requests(), 0);
}

/// A message without the property is counted by the server and not by the comparison. The listing
/// names it, so it is known for mail, and the window is proven whole.
#[tokio::test]
async fn a_message_without_a_message_id_does_not_keep_the_window_unproven() {
    for cap in [CAP, usize::MAX] {
        let mut messages = hourly(CAP + 30);
        messages.push(("noid".to_owned(), (FLOOR + 500 * 3_600) * 1000));
        let synced = Synced::new(messages);
        synced.server().cap = cap;
        let chunks = synced.chunks(window()).await;
        assert_same(&handed_over(&chunks), &synced.server().keys());
        assert!(chunks.last().unwrap().is_reconcile_final(), "{cap}");
    }
}

/// Graph gives a message whose `Message-ID` is empty as `<>`, and counts it.
#[tokio::test]
async fn a_message_with_an_empty_message_id_costs_no_listing() {
    let mut messages = hourly(20);
    messages.push(("bare".to_owned(), (FLOOR + 90) * 1000));
    let synced = Synced::new(messages);
    assert!(
        synced
            .chunks(window())
            .await
            .last()
            .unwrap()
            .is_reconcile_final()
    );
    assert_eq!(synced.server().list_requests(), 0);
}

/// A host reading the folder as a feed is told of a listing, whether the window was read whole or
/// not.
#[tokio::test]
async fn a_feed_reads_either_ending_as_a_listing() {
    for messages in [hourly(CAP + 30), with_a_crowded_second(CAP + 30)] {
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

#[path = "capped_folder_failure_tests.rs"]
mod failure_tests;
