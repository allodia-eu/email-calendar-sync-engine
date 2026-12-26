//! Which passes may be decided from, and what an unfinished one hands on.

use engine_core::{
    ids::{MailboxId, ProviderKey},
    sync::SyncWindow,
};

use super::*;
use crate::{
    FeedStream, ListedAfter, RAW_STATE_FEED, SyncKind,
    feed_test_support::{at, flagged, folder, key, message, moved, read, read_within, scope},
};

/// A feed that replays `items` whatever it is asked, and lists the mail of one folder.
pub(super) struct Replayed {
    guarantee: FeedGuarantee,
    items: Vec<FeedItem>,
    /// What the stream fails with behind its items, if it fails.
    failure: Option<fn() -> PassFailure>,
}

impl Replayed {
    pub(super) fn explicit(items: Vec<FeedItem>) -> Self {
        Self {
            guarantee: FeedGuarantee::EndsExplicitly,
            items,
            failure: None,
        }
    }

    pub(super) fn proving(self, guarantee: FeedGuarantee) -> Self {
        Self { guarantee, ..self }
    }

    pub(super) fn throttled_after(items: Vec<FeedItem>) -> Self {
        Self::failing_after(items, || {
            PassFailure::Failed(ProviderError::rate_limited("429", None))
        })
    }

    pub(super) fn failing_after(items: Vec<FeedItem>, failure: fn() -> PassFailure) -> Self {
        Self {
            failure: Some(failure),
            ..Self::explicit(items)
        }
    }
}

impl MailFeed for Replayed {
    fn scopes(&self) -> Vec<FeedScope> {
        vec![scope()]
    }

    fn scope_for(&self, asked: &MailboxId) -> Option<FeedScope> {
        (*asked == folder("inbox")).then(scope)
    }

    fn guarantee(&self) -> FeedGuarantee {
        self.guarantee
    }

    fn pass<'a>(
        &'a self,
        _: &'a FeedScope,
        _: Option<&'a Checkpoint>,
        _: MailboxWindows,
        _: FeedTuning,
    ) -> FeedPass<'a> {
        let failure = self.failure.map(|failure| Err(failure()));
        let items = self.items.clone().into_iter().map(Ok).chain(failure);
        let stream: FeedStream<'a> = Box::pin(futures_util::stream::iter(items));
        FeedPass::new(stream)
    }
}

fn delta(changes: FeedChanges) -> FeedItem {
    FeedItem::Changes(SyncKind::Delta, changes)
}

/// A first page: an arrival, a flag, a move, and a message destroyed.
pub(super) fn first_page() -> Vec<FeedItem> {
    let changes = FeedChanges {
        changed: vec![message("m1"), message("m2")],
        patched: vec![flagged("m3"), moved("m4", "archive")],
        removed: vec![key("m5")],
        ..FeedChanges::default()
    };
    vec![delta(changes), FeedItem::Checkpoint(at("s2"))]
}

/// What happened between the pages: the first arrival is destroyed, the second flagged, the move
/// undone, and another message arrives.
pub(super) fn second_page() -> Vec<FeedItem> {
    let changes = FeedChanges {
        changed: vec![message("m6")],
        patched: vec![flagged("m2"), moved("m4", "inbox")],
        removed: vec![key("m1")],
        ..FeedChanges::default()
    };
    vec![delta(changes), FeedItem::Checkpoint(at("s3"))]
}

pub(super) fn exhausted(from: &str, to: &str) -> FeedItem {
    FeedItem::End(PassOutcome::Exhausted {
        from: at(from),
        to: at(to),
    })
}

fn ids(messages: &[Message]) -> Vec<&str> {
    messages.iter().map(|m| m.id.key().as_str()).collect()
}

async fn unfinished(feed: &Replayed) -> Unfinished {
    match read(feed, &scope(), Some(&at("s1"))).await {
        Ok(Collected::Unfinished(part)) => part,
        other => panic!("not an unfinished pass: {other:?}"),
    }
}

#[tokio::test]
async fn a_finished_delta_holds_each_message_as_it_last_was() {
    let mut items = first_page();
    items.extend(second_page());
    items.push(exhausted("s1", "s3"));
    let read = read(&Replayed::explicit(items), &scope(), Some(&at("s1"))).await;
    let Ok(Collected::Finished(finished)) = read else {
        panic!("an exhausted delta finishes: {read:?}");
    };
    assert_eq!(finished.coverage(), &Coverage::Since(at("s1")));
    assert_eq!(finished.to(), &at("s3"));
    let changes = finished.changes();
    assert_eq!(ids(&changes.changed), ["m2", "m6"], "m1 is gone");
    assert_eq!(changes.removed, [key("m5"), key("m1")]);
    assert_eq!(
        changes.patched,
        [flagged("m3"), flagged("m2"), moved("m4", "inbox")]
    );
}

#[tokio::test]
async fn an_unfinished_pass_hands_on_all_it_saw_and_where_to_resume() {
    for (end, why, resume) in [
        (None, Stopped::Interrupted, "s3"),
        (
            Some(PassOutcome::CutShort { at: at("s3") }),
            Stopped::CutShort,
            "s3",
        ),
        (
            Some(PassOutcome::Progress { at: at("s3") }),
            Stopped::Unproven,
            "s3",
        ),
        (
            Some(PassOutcome::Listed {
                at: at("s3"),
                after: ListedAfter::LostCheckpoint,
            }),
            Stopped::Listed(ListedAfter::LostCheckpoint),
            "s3",
        ),
    ] {
        let mut items = first_page();
        items.extend(second_page());
        items.extend(end.map(FeedItem::End));
        let part = unfinished(&Replayed::explicit(items)).await;
        assert_eq!((part.why(), part.resume()), (why, &at(resume)));
        assert_eq!(ids(part.seen().messages()), ["m2", "m6"]);
        assert_eq!(part.seen().destroyed(), [key("m5"), key("m1")]);
        assert_eq!(
            part.seen().state_changes(),
            [flagged("m3"), flagged("m2"), moved("m4", "inbox")]
        );
    }
}

/// The pass that resumes starts behind the destroy, so only the unfinished one can tell of it.
#[tokio::test]
async fn a_destroy_seen_by_an_unfinished_pass_reaches_the_next_one() {
    let cut = Replayed::explicit(first_page());
    let part = unfinished(&cut).await;
    let mut items = second_page();
    items.push(exhausted("s2", "s3"));
    let rest = Replayed::explicit(items);
    let Ok(Collected::Finished(finished)) = read(&rest, &scope(), Some(part.resume())).await else {
        panic!("the resumed pass finishes");
    };
    assert!(!finished.changes().removed.contains(&key("m5")));

    let gone: Vec<&ProviderKey> = part
        .seen()
        .destroyed()
        .iter()
        .chain(&finished.changes().removed)
        .collect();
    assert_eq!(gone, [&key("m5"), &key("m1")]);
}

#[tokio::test]
async fn a_feed_that_proves_no_end_finishes_no_delta() {
    let feed = Replayed::explicit(vec![exhausted("s1", "s2")]).proving(FeedGuarantee::ProgressOnly);
    assert_eq!(unfinished(&feed).await.why(), Stopped::Unproven);
}

#[tokio::test]
async fn an_answer_for_another_baseline_or_scope_is_refused() {
    let elsewhere = Checkpoint::new(
        FeedScope::new(scope().scope().clone(), RAW_STATE_FEED + 1),
        at("s2").state().clone(),
    );
    for outcome in [
        PassOutcome::Exhausted {
            from: at("s9"),
            to: at("s2"),
        },
        PassOutcome::Exhausted {
            from: at("s1"),
            to: elsewhere.clone(),
        },
        PassOutcome::Progress { at: elsewhere },
    ] {
        let feed = Replayed::explicit(vec![FeedItem::End(outcome)]);
        let answer = read(&feed, &scope(), Some(&at("s1"))).await;
        assert!(matches!(answer, Err(PassFailure::Failed(_))), "{answer:?}");
    }
}

/// A delta throttled late: what came before the checkpoint is not asked for again, so the failure
/// hands on both.
#[tokio::test]
async fn a_pass_that_fails_after_a_checkpoint_says_how_far_it_got() {
    let window = || MailboxWindows::new(SyncWindow::full());
    let throttled = async |items| {
        let feed = Replayed::throttled_after(items);
        let from = at("s1");
        Collected::read(
            &feed,
            &scope(),
            Some(&from),
            window(),
            FeedTuning::default(),
        )
        .await
        .expect_err("the pass failed")
    };
    let stopped = throttled(first_page()).await;
    assert!(
        matches!(&stopped.failure, PassFailure::Failed(e)
            if e.class() == engine_core::error::FailureClass::RateLimited),
        "{stopped:?}"
    );
    let reached = stopped.reached.expect("a checkpoint was reached");
    assert_eq!(
        (reached.resume(), reached.seen().destroyed()),
        (&at("s2"), &[key("m5")][..])
    );

    let mut unmarked = first_page();
    unmarked.pop();
    assert!(throttled(unmarked).await.reached.is_none());

    let elsewhere = Checkpoint::new(
        FeedScope::new(scope().scope().clone(), RAW_STATE_FEED + 1),
        at("s2").state().clone(),
    );
    let foreign = throttled(vec![FeedItem::Checkpoint(elsewhere)]).await;
    assert!(foreign.reached.is_none(), "{foreign:?}");
}

/// The compile-fail example on [`Finished`] names this function; a rename must fail here.
#[tokio::test]
async fn only_this_module_collects_a_stream() {
    let stream: FeedStream<'_> = Box::pin(futures_util::stream::iter([Ok(exhausted("s1", "s2"))]));
    let collected =
        Collected::collect(FeedPass::new(stream), FeedGuarantee::EndsExplicitly, |m| m).await;
    assert!(matches!(collected, Ok(Collected::Finished(_))));
}

fn received(at: &str) -> UtcDateTime {
    at.parse().unwrap()
}

#[tokio::test]
async fn a_pass_covers_only_the_folders_its_scope_lists() {
    let feed = Replayed::explicit(vec![exhausted("s1", "s2")]);
    let Ok(Collected::Finished(finished)) = read(&feed, &scope(), Some(&at("s1"))).await else {
        panic!("finishes");
    };
    // A delta reports a change to a message of any age, so its date does not matter.
    for date in [Some(received("2020-01-31T09:00:00Z")), None] {
        assert!(finished.covers(&feed, &folder("inbox"), date));
        assert!(!finished.covers(&feed, &folder("archive"), date));
    }
}

/// Mail from before the window is not listed, whether it is in the folder or not, so its absence
/// says nothing: a delta that became a snapshot would otherwise read as "gone".
#[tokio::test]
async fn a_snapshot_covers_no_message_from_before_its_window() {
    let april = SyncWindow::since(CalendarDate::new(2026, 4, 1).unwrap());
    let finish = async |window: MailboxWindows| {
        let feed = Replayed::explicit(vec![FeedItem::End(PassOutcome::Complete {
            to: at("s9"),
            window: window.clone(),
            fell_back: true,
        })]);
        match read_within(&feed, &scope(), Some(&at("s1")), window).await {
            Ok(Collected::Finished(finished)) => (feed, finished),
            other => panic!("a complete snapshot finishes: {other:?}"),
        }
    };
    let inbox = folder("inbox");

    let (feed, bounded) = finish(MailboxWindows::new(april)).await;
    for (date, covered) in [
        (Some(received("2026-01-15T12:00:00Z")), false),
        (Some(received("2026-03-31T23:59:59Z")), false),
        // The floor's own day may have begun elsewhere at another hour.
        (Some(received("2026-04-01T12:00:00Z")), false),
        (Some(received("2026-04-02T00:00:00Z")), true),
        (None, false),
    ] {
        assert_eq!(bounded.covers(&feed, &inbox, date), covered, "{date:?}");
    }
    assert!(!bounded.covers(
        &feed,
        &folder("archive"),
        Some(received("2026-05-01T00:00:00Z"))
    ));

    let january = SyncWindow::since(CalendarDate::new(2026, 1, 1).unwrap());
    let deepened = MailboxWindows::new(april).deepen(inbox.clone(), january);
    let (feed, deepened) = finish(deepened).await;
    assert!(deepened.covers(&feed, &inbox, Some(received("2026-01-15T12:00:00Z"))));

    let (feed, whole) = finish(MailboxWindows::new(SyncWindow::full())).await;
    assert!(whole.covers(&feed, &inbox, Some(received("1999-01-15T12:00:00Z"))));
    assert!(whole.covers(&feed, &inbox, None));
}

#[test]
fn a_message_listed_again_after_a_destroy_is_held() {
    let mut net = NetChanges::default();
    net.absorb(FeedChanges {
        patched: vec![flagged("m1")],
        removed: vec![key("m1"), key("m2")],
        ..FeedChanges::default()
    });
    net.absorb(FeedChanges {
        changed: vec![message("m1")],
        ..FeedChanges::default()
    });
    let held = net.into_changes();
    assert_eq!(ids(&held.changed), ["m1"]);
    assert_eq!(
        (held.patched.len(), &held.removed[..]),
        (0, &[key("m2")][..])
    );
}

/// The server holds it, whatever this adapter makes of it: it is neither gone nor as it was.
#[test]
fn a_message_that_could_not_be_read_is_named_until_it_is() {
    let named = |id: &str| FeedChanges {
        unreadable: vec![key(id)],
        ..FeedChanges::default()
    };
    let mut net = NetChanges::default();
    net.absorb(FeedChanges {
        changed: vec![message("m1")],
        removed: vec![key("m2")],
        ..FeedChanges::default()
    });
    for id in ["m1", "m2", "m3", "m4", "m4"] {
        net.absorb(named(id));
    }
    net.absorb(FeedChanges {
        changed: vec![message("m3")],
        ..FeedChanges::default()
    });
    let held = net.into_changes();
    assert_eq!(ids(&held.changed), ["m1", "m3"]);
    assert_eq!(held.removed, []);
    assert_eq!(held.unreadable, [key("m1"), key("m2"), key("m4")]);
}

/// The same holds of one the server gave no content for, which is named apart.
#[test]
fn a_withheld_message_is_named_until_it_is_given_or_destroyed() {
    let mut net = NetChanges::default();
    net.absorb(FeedChanges {
        removed: vec![key("m1")],
        ..FeedChanges::default()
    });
    let withheld = FeedChanges {
        withheld: ["m1", "m2", "m3"].map(key).to_vec(),
        ..FeedChanges::default()
    };
    assert!(!withheld.is_empty());
    net.absorb(withheld);
    net.absorb(FeedChanges {
        changed: vec![message("m2")],
        removed: vec![key("m3")],
        ..FeedChanges::default()
    });
    let held = net.into_changes();
    assert_eq!(held.withheld, [key("m1")]);
    assert_eq!(held.removed, [key("m3")]);
    assert_eq!(held.unreadable, []);
}

/// A state change is news of a message the server holds, so it takes back an earlier destroy. A
/// destroy after it takes the change back.
#[test]
fn a_state_change_and_a_destroy_of_one_message_leave_the_later() {
    let destroyed = || FeedChanges {
        removed: vec![key("m1"), key("m2")],
        ..FeedChanges::default()
    };
    let changed = || FeedChanges {
        patched: vec![flagged("m1")],
        ..FeedChanges::default()
    };
    let mut net = NetChanges::default();
    net.absorb(destroyed());
    net.absorb(changed());
    let back = net.into_changes();
    assert_eq!(back.removed, [key("m2")]);
    assert_eq!(back.patched, [flagged("m1")]);

    let mut net = NetChanges::default();
    net.absorb(changed());
    net.absorb(destroyed());
    let gone = net.into_changes();
    assert_eq!(gone.removed, [key("m1"), key("m2")]);
    assert_eq!(gone.patched, []);
}

/// The message a host looks for, by its `Message-ID` for example, may be the one nobody could
/// read, so its absence proves nothing.
#[tokio::test]
async fn a_pass_with_an_unreadable_message_covers_none() {
    let inbox = folder("inbox");
    for (unreadable, covers) in [(vec![], true), (vec![key("m1")], false)] {
        let changes = FeedChanges {
            unreadable,
            ..FeedChanges::default()
        };
        let feed = Replayed::explicit(vec![delta(changes), exhausted("s1", "s2")]);
        let Ok(Collected::Finished(finished)) = read(&feed, &scope(), Some(&at("s1"))).await else {
            panic!("the pass reached its end");
        };
        assert_eq!(finished.covers(&feed, &inbox, None), covers);
    }
}

/// At this size a cost that grew with what is already held would take minutes, not the fraction of
/// a second it takes. Nothing here asserts a bound: that shows as a run that does not end.
#[test]
fn a_pass_in_items_of_one_message_is_netted_in_order() {
    let count = 50_000;
    let mut net = NetChanges::default();
    for n in 0..count {
        net.absorb(FeedChanges {
            changed: vec![message(&format!("m{n}"))],
            ..FeedChanges::default()
        });
    }
    let held = net.into_changes().changed;
    assert_eq!(held.len(), count);
    assert_eq!(held.last(), Some(&message(&format!("m{}", count - 1))));
}

#[test]
fn a_split_keeps_every_change_in_an_order_that_reads_back_whole() {
    let changes = || FeedChanges {
        changed: ["m1", "m2", "m3", "m4", "m5"].map(message).to_vec(),
        patched: vec![flagged("m5")],
        removed: vec![key("gone")],
        ..FeedChanges::default()
    };
    assert_eq!(changes().split(0), [changes()]);
    let items = changes().split(2);
    let sizes: Vec<(usize, usize)> = items
        .iter()
        .map(|item| (item.changed.len(), item.removed.len()))
        .collect();
    assert_eq!(sizes, [(2, 1), (2, 0), (1, 0)]);
    let mut whole = NetChanges::default();
    for item in items {
        whole.absorb(item);
    }
    assert_eq!(whole.into_changes(), changes());
}
