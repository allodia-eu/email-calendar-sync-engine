//! What a pass over a feed may conclude, and which cursor it leaves: only a proven end speaks for
//! the mail the pass did not name.

use engine_core::{
    sync::{MailboxWindows, StampedCursor},
    time::CalendarDate,
};
use engine_provider::{FeedChanges, FeedGuarantee, FeedItem, ListedAfter, PassOutcome, SyncKind};
use engine_store::MailSelector;

use super::{
    feed_fake::{Feeding, Items, arrived, at, broken, checkpoint, email_scope, listed, said},
    *,
};
use crate::{MailSyncReport, SyncError, queue_mail_edit};

type TestStore = SqliteStore<ManualClock>;

pub(super) fn full() -> MailboxWindows {
    MailboxWindows::new(SyncWindow::full())
}

fn since(month: u8) -> MailboxWindows {
    SyncWindow::since(CalendarDate::new(2026, month, 1).unwrap()).into()
}

pub(super) fn complete(to: &str) -> FeedItem {
    complete_within(to, full())
}

fn complete_within(to: &str, window: MailboxWindows) -> FeedItem {
    ended(PassOutcome::Complete {
        to: at(to),
        window,
        fell_back: false,
    })
}

pub(super) fn exhausted(from: &str, to: &str) -> FeedItem {
    let (from, to) = (at(from), at(to));
    ended(PassOutcome::Exhausted { from, to })
}

fn ended(outcome: PassOutcome) -> FeedItem {
    FeedItem::End(outcome)
}

/// The first pass of every test: `m1` and `m2`, at `1`.
pub(super) fn first() -> Items {
    first_within(full())
}

fn first_within(window: MailboxWindows) -> Items {
    let whole = complete_within("1", window);
    said(vec![listed(&["m1", "m2"], 2), whole])
}

pub(super) async fn pass(p: &Feeding, store: &TestStore, window: MailboxWindows) -> MailSyncReport {
    watched(p, store, window, &IgnoreCommits).await
}

async fn watched<O: SyncObserver>(
    p: &Feeding,
    store: &TestStore,
    window: MailboxWindows,
    observer: &O,
) -> MailSyncReport {
    let provider = core::slice::from_ref(p);
    let tuning = StreamTuning::new(0, 0).within(window);
    let ttl = Duration::from_mins(1);
    sync_mail(provider, store, &account(), worker(), ttl, tuning, observer).await
}

fn failure(report: &MailSyncReport) -> &ProviderError {
    match report.first_error() {
        Some(SyncError::Provider(error)) => error,
        other => panic!("the pass fails: {other:?}"),
    }
}

/// The cursor stored, with the depth beside it.
pub(super) async fn stored(store: &TestStore) -> StampedCursor {
    let scope = email_scope(&account());
    let state = store.load_sync_state(account(), &scope);
    StampedCursor::parse(state.await.unwrap().expect("a cursor"))
}

/// The messages held, with whether each shows flagged.
pub(super) async fn held(store: &TestStore) -> Vec<(String, bool)> {
    let accounts = [account()];
    let rows = store.list_mail(&accounts, MailSelector::Newest, usize::MAX);
    let rows = rows.await.unwrap();
    let mut held: Vec<_> = rows
        .iter()
        .map(|row| (row.mail.key.as_str().to_owned(), row.mail.flags.flagged()))
        .collect();
    held.sort();
    held
}

/// A store after [`first`], in which `m2` is flagged and the answer to that was lost.
async fn unanswered(p: &Feeding) -> TestStore {
    unanswered_at(p, clock()).await
}

/// [`unanswered`], by `clock`.
pub(super) async fn unanswered_at(p: &Feeding, clock: ManualClock) -> TestStore {
    let store = SqliteStore::open_in_memory(clock.clone()).unwrap();
    assert!(pass(p, &store, full()).await.is_ok());
    let flag = MailEdit::set_flagged(key("m2"), true);
    let queued = queue_mail_edit(&store, &account(), "flag", &flag).await;
    queued.unwrap();
    let ttl = Duration::from_mins(1);
    let drained = drain_outbox(p, &store, &account(), worker(), ttl).await;
    drained.unwrap();
    clock.advance(Duration::from_secs(5));
    store
}

pub(super) fn rows(held: &[(&str, bool)]) -> Vec<(String, bool)> {
    let owned = |&(id, flagged): &(&str, bool)| (id.to_owned(), flagged);
    held.iter().map(owned).collect()
}

#[tokio::test]
async fn a_proven_end_speaks_for_what_the_pass_did_not_name() {
    let p = Feeding::new([
        first(),
        said(vec![arrived(&["m3"]), checkpoint("2"), exhausted("1", "2")]),
    ]);
    let store = unanswered(&p).await;
    assert!(pass(&p, &store, full()).await.is_ok());
    let all = rows(&[("m1", false), ("m2", false), ("m3", false)]);
    assert_eq!(held(&store).await, all, "the flag is settled as not made");

    let p = Feeding::new([first(), said(vec![listed(&["m2"], 1), complete("2")])]);
    let store = unanswered(&p).await;
    let report = pass(&p, &store, full()).await;
    assert_eq!(report.tombstoned(), 1);
    assert_eq!(held(&store).await, rows(&[("m2", false)]));
}

/// No other ending removes `m1`, which the pass did not list, or settles the flag on `m2`. Each
/// leaves the cursor at the last point the pass reached.
#[tokio::test]
async fn no_other_end_removes_or_settles_anything() {
    let listing = || listed(&["m3"], 1);
    let delta = || vec![arrived(&["m3"]), checkpoint("2")];
    let progress = ended(PassOutcome::Progress { at: at("2") });
    let cut_short = ended(PassOutcome::CutShort { at: at("3") });
    let mut cases = vec![
        ("progress", said(vec![listing(), progress]), true, "2"),
        (
            "cut short",
            said([delta(), vec![cut_short]].concat()),
            true,
            "3",
        ),
        ("a bare end", said(delta()), false, "2"),
        ("a bare end of a listing", said(vec![listing()]), false, "1"),
        ("an error", broken(delta()), false, "2"),
        ("an error in a listing", broken(vec![listing()]), false, "1"),
    ];
    for after in [ListedAfter::NoCheckpoint, ListedAfter::LostCheckpoint] {
        let at = at("2");
        let end = ended(PassOutcome::Listed { at, after });
        cases.push(("listed", said(vec![listing(), end]), true, "2"));
    }
    for (name, items, ok, cursor) in cases {
        let p = Feeding::new([first(), items]);
        let store = unanswered(&p).await;
        let report = pass(&p, &store, full()).await;
        assert_eq!(report.is_ok(), ok, "{name}: {report:?}");
        if !ok {
            assert_eq!(failure(&report).class(), FailureClass::Retryable, "{name}");
        }
        assert_eq!(report.tombstoned(), 0, "{name}");
        let held = held(&store).await;
        assert_eq!(held[..2], rows(&[("m1", false), ("m2", true)]), "{name}");
        assert_eq!(stored(&store).await.cursor().as_str(), cursor, "{name}");
    }
}

/// Such a feed would never settle the flag or remove a message, so the mail is read from the
/// stream, whose end the sync takes as whole.
#[tokio::test]
async fn a_feed_that_proves_no_absence_is_not_read() {
    for guarantee in [FeedGuarantee::MayLag, FeedGuarantee::ProgressOnly] {
        let mut p = Feeding::new([first()]);
        let store = unanswered(&p).await;
        p.guarantee = guarantee;
        let changed = vec![message("m3", "a", "Hello")];
        let chunk = EmailChunk::additive(changed, Vec::new(), None, SyncState::new("2"));
        p.streams.lock().unwrap().push_back(vec![Ok(chunk)]);
        assert!(pass(&p, &store, full()).await.is_ok());
        assert_eq!(p.asked.lock().unwrap().len(), 1, "{guarantee:?}");
        let all = rows(&[("m1", false), ("m2", false), ("m3", false)]);
        assert_eq!(held(&store).await, all, "{guarantee:?}");
        assert_eq!(stored(&store).await.cursor().as_str(), "2");
    }
}

/// The depth beside a stored cursor is this layer's: the feed is handed its own cursor, and what
/// it answers is never stored without the depth.
#[tokio::test]
async fn the_feed_never_sees_the_depth_and_the_store_always_does() {
    let p = Feeding::new([
        first_within(since(4)),
        broken(vec![arrived(&["m3"]), checkpoint("2")]),
        said(vec![ended(PassOutcome::CutShort { at: at("3") })]),
        said(vec![exhausted("3", "4")]),
    ]);
    let store = SqliteStore::open_in_memory(clock()).unwrap();
    for (cursor, ok) in [("1", true), ("2", false), ("3", true), ("4", true)] {
        assert_eq!(pass(&p, &store, since(4)).await.is_ok(), ok, "{cursor}");
        let stored = stored(&store).await;
        assert_eq!(stored.cursor().as_str(), cursor);
        assert_eq!(stored.covered(), &since(4), "{cursor}");
    }
    let asked = p.asked.lock().unwrap();
    let cursors: Vec<_> = asked.iter().map(|(from, _)| from.as_ref()).collect();
    let state = |state| SyncState::new(state);
    let (one, two, three) = (state("1"), state("2"), state("3"));
    assert_eq!(cursors, [None, Some(&one), Some(&two), Some(&three)]);
    assert!(asked.iter().all(|(_, depth)| depth == &since(4)));
}

/// An answer that came and could not be read is no withheld one, so the cursor stays before it: the
/// page is not stored, nor any checkpoint behind it, and every later pass meets it again.
#[tokio::test]
async fn a_message_that_cannot_be_read_fails_the_pass_and_holds_the_cursor() {
    let unreadable = |kind| {
        let changes = FeedChanges {
            changed: vec![message("m4", "a", "Hello")],
            unreadable: vec![key("m5")],
            ..FeedChanges::default()
        };
        FeedItem::Changes(kind, changes)
    };
    let page = || unreadable(SyncKind::Delta);
    let p = Feeding::new([
        first(),
        said(vec![
            arrived(&["m3"]),
            checkpoint("2"),
            page(),
            checkpoint("3"),
            exhausted("1", "3"),
        ]),
        said(vec![page(), checkpoint("3"), exhausted("2", "3")]),
        said(vec![unreadable(SyncKind::Snapshot), complete("3")]),
    ]);
    let store = unanswered(&p).await;
    for _ in 0..3 {
        let report = pass(&p, &store, full()).await;
        assert_eq!(failure(&report).class(), FailureClass::Permanent);
        assert_eq!(stored(&store).await.cursor().as_str(), "2");
        let read = rows(&[("m1", false), ("m2", true), ("m3", false)]);
        assert_eq!(held(&store).await, read);
    }
}

/// `m4`, read, beside `m5`, which the server gave no content for.
fn withholding(kind: SyncKind) -> FeedItem {
    let changes = FeedChanges {
        changed: vec![message("m4", "a", "Hello")],
        present: vec![key("m4")],
        withheld: vec![key("m5")],
        ..FeedChanges::default()
    };
    FeedItem::Changes(kind, changes)
}

fn withheld(report: &MailSyncReport) -> usize {
    report.folders.iter().map(|folder| folder.withheld).sum()
}

/// The rest is stored, the cursor moves on and the report counts the message. The pass settles no
/// flag, even at an end that is proven otherwise.
#[tokio::test]
async fn a_withheld_message_is_passed_over_and_counted() {
    let listed_at = PassOutcome::Listed {
        at: at("2"),
        after: ListedAfter::LostCheckpoint,
    };
    for end in [exhausted("1", "2"), ended(listed_at)] {
        let p = Feeding::new([
            first(),
            said(vec![withholding(SyncKind::Delta), end]),
            said(vec![exhausted("2", "2")]),
        ]);
        let store = unanswered(&p).await;
        let report = pass(&p, &store, full()).await;
        assert!(report.is_ok(), "{report:?}");
        assert_eq!(withheld(&report), 1);
        assert_eq!(stored(&store).await.cursor().as_str(), "2");
        let unsettled = rows(&[("m1", false), ("m2", true), ("m4", false)]);
        assert_eq!(held(&store).await, unsettled);

        let report = pass(&p, &store, full()).await;
        assert_eq!(withheld(&report), 0);
        let settled = rows(&[("m1", false), ("m2", false), ("m4", false)]);
        assert_eq!(held(&store).await, settled, "a later whole pass settles it");
    }
}

/// A whole listing removes what it did not name. A withheld message the store has is named, so it
/// stays as it was, with its unanswered flag.
#[tokio::test]
async fn a_listing_keeps_a_withheld_message_the_store_has() {
    let changes = FeedChanges {
        withheld: vec![key("m2")],
        ..FeedChanges::default()
    };
    let changes = FeedItem::Changes(SyncKind::Snapshot, changes);
    let p = Feeding::new([
        first(),
        said(vec![listed(&["m3"], 2), changes, complete("2")]),
    ]);
    let store = unanswered(&p).await;
    let report = pass(&p, &store, full()).await;
    assert_eq!((report.tombstoned(), withheld(&report)), (1, 1));
    assert_eq!(held(&store).await, rows(&[("m2", true), ("m3", false)]));
    assert_eq!(stored(&store).await.cursor().as_str(), "2");
}

/// A feed that fails still fails the pass, and what it had passed over is counted all the same.
#[tokio::test]
async fn a_pass_that_fails_after_a_withheld_message_counts_it() {
    let items = broken(vec![withholding(SyncKind::Delta), checkpoint("2")]);
    let p = Feeding::new([first(), items]);
    let store = unanswered(&p).await;
    let report = pass(&p, &store, full()).await;
    assert_eq!(failure(&report).class(), FailureClass::Retryable);
    assert_eq!(withheld(&report), 1);
    assert_eq!(stored(&store).await.cursor().as_str(), "2");
}

/// A delta reports old mail filed anew, which the window keeps out. A snapshot was asked for the
/// window, and what it lists is kept.
#[tokio::test]
async fn the_window_filters_a_delta_and_no_snapshot() {
    let dated = |kind, id| {
        let mut old = message(id, "a", "Hello");
        old.received_at = Some("2026-01-10T09:00:00Z".parse().unwrap());
        let changes = FeedChanges {
            present: vec![key(id)],
            changed: vec![old],
            ..FeedChanges::default()
        };
        FeedItem::Changes(kind, changes)
    };
    let p = Feeding::new([
        said(vec![
            dated(SyncKind::Snapshot, "m1"),
            complete_within("1", since(4)),
        ]),
        said(vec![dated(SyncKind::Delta, "m2"), exhausted("1", "2")]),
    ]);
    let store = SqliteStore::open_in_memory(clock()).unwrap();
    for _ in 0..2 {
        assert!(pass(&p, &store, since(4)).await.is_ok());
        assert_eq!(held(&store).await, rows(&[("m1", false)]));
    }
}

/// `(fetched, total, widening)` of each commit a pass reports, with the messages it brought.
type Seen = (usize, Option<usize>, bool, Vec<String>);

fn seen(commit: &SyncCommit<'_>) -> Seen {
    let brought = commit.upserted.iter().map(|m| m.id.as_str().to_owned());
    let (fetched, total) = (commit.fetched, commit.total);
    (fetched, total, commit.widening, brought.collect())
}

async fn progress(p: &Feeding, window: MailboxWindows, store: &TestStore) -> Vec<Seen> {
    let commits = Mutex::new(Vec::new());
    let scope = email_scope(&account());
    let observer = |commit: &SyncCommit<'_>| {
        if commit.scope == &scope {
            commits.lock().unwrap().push(seen(commit));
        }
    };
    watched(p, store, window, &observer).await;
    commits.into_inner().unwrap()
}

#[tokio::test]
async fn progress_reaches_the_observer_with_the_total_and_counts_a_message_once() {
    let p = Feeding::new([
        said(vec![
            listed(&["m1", "m2"], 3),
            listed(&["m2", "m3"], 3),
            complete("1"),
        ]),
        said(vec![listed(&[], 0), complete("2")]),
    ]);
    let store = SqliteStore::open_in_memory(clock()).unwrap();
    let brought = |ids: &[&str]| ids.iter().map(|&id| id.to_owned()).collect();
    assert_eq!(
        progress(&p, full(), &store).await,
        [
            (2, Some(3), false, brought(&["m1", "m2"])),
            (3, Some(3), false, brought(&["m2", "m3"])),
            (3, Some(3), false, brought(&[])),
        ]
    );
    let empty = [(0, Some(0), false, brought(&[]))];
    assert_eq!(progress(&p, full(), &store).await, empty);
    assert_eq!(held(&store).await, rows(&[]));
}

/// A state change is the later word on a message the same item lists whole.
#[tokio::test]
async fn a_state_change_is_applied_over_the_message_listed_beside_it() {
    let flagged = [Keyword::system(engine_core::mail::SystemKeyword::Flagged)];
    let changes = FeedChanges {
        changed: vec![message("m3", "a", "Hello")],
        patched: ["m1", "m3"]
            .map(|id| MailStateChange::keywords(key(id), flagged.iter().cloned().collect()))
            .to_vec(),
        ..FeedChanges::default()
    };
    let changes = FeedItem::Changes(SyncKind::Delta, changes);
    let p = Feeding::new([first(), said(vec![changes, exhausted("1", "2")])]);
    let store = SqliteStore::open_in_memory(clock()).unwrap();
    pass(&p, &store, full()).await;
    let named = Mutex::new(Vec::new());
    let observer = |commit: &SyncCommit<'_>| {
        let patched = commit.patched.iter().map(|change| change.key.clone());
        named.lock().unwrap().extend(patched);
    };
    watched(&p, &store, full(), &observer).await;
    assert_eq!(named.into_inner().unwrap(), [key("m1"), key("m3")]);
    let all = rows(&[("m1", true), ("m2", false), ("m3", true)]);
    assert_eq!(held(&store).await, all);
}

/// Where a widening reopens, a pass that continues it reads on from the reopen's own cursor, and
/// speaks for no mail but what it brings.
#[tokio::test]
async fn a_pass_that_continues_a_reopen_is_the_widenings_and_settles_nothing() {
    let reopened = EmailChunk::additive(
        vec![message("m3", "a", "Hello")],
        Vec::new(),
        None,
        SyncState::new("page=1"),
    );
    let broken = Err(ProviderError::retryable("connection reset"));
    let p = Feeding::new([
        first_within(since(4)),
        said(vec![exhausted("1", "1")]),
        said(vec![arrived(&["m4"]), exhausted("page=1", "done")]),
    ]);
    p.streams
        .lock()
        .unwrap()
        .push_back(vec![Ok(reopened), broken]);
    p.streams.lock().unwrap().push_back(Vec::new());
    let clock = clock();
    let store = SqliteStore::open_in_memory(clock.clone()).unwrap();
    assert!(pass(&p, &store, since(4)).await.is_ok());
    assert!(!pass(&p, &store, since(1)).await.is_ok());

    let flag = MailEdit::set_flagged(key("m2"), true);
    let queued = queue_mail_edit(&store, &account(), "flag", &flag).await;
    queued.unwrap();
    let ttl = Duration::from_mins(1);
    let drained = drain_outbox(&p, &store, &account(), worker(), ttl).await;
    drained.unwrap();
    clock.advance(Duration::from_secs(5));

    let commits = progress(&p, since(1), &store).await;
    assert_eq!(commits[0], (1, None, true, vec!["m4".to_owned()]));
    assert!(commits.iter().all(|(_, _, widening, _)| *widening));
    assert!(held(&store).await.contains(&("m2".to_owned(), true)));
    let stored = stored(&store).await;
    assert_eq!(
        (stored.cursor().as_str(), stored.covered()),
        ("done", &since(1))
    );
}

/// A feed at another version writes cursors the store does not hold.
#[tokio::test]
async fn a_feed_that_does_not_offer_the_stored_scope_fails_and_changes_nothing() {
    let mut p = Feeding::new([first()]);
    let store = SqliteStore::open_in_memory(clock()).unwrap();
    assert!(pass(&p, &store, full()).await.is_ok());
    p.version += 1;
    let report = pass(&p, &store, full()).await;
    assert_eq!(failure(&report).class(), FailureClass::InvalidState);
    assert_eq!(stored(&store).await.cursor().as_str(), "1");
}
