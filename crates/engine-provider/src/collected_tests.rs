//! Which passes may be decided from, and what an unfinished one hands on.

use engine_core::{ids::MailboxId, sync::MailboxWindows};

use super::*;
use crate::{
    FeedStream, RAW_STATE_FEED, SyncKind,
    feed_test_support::{at, flagged, folder, key, message, moved, read, scope},
};

/// A feed that replays `items` whatever it is asked, and lists the mail of one folder.
struct Replayed {
    guarantee: FeedGuarantee,
    items: Vec<FeedItem>,
}

impl Replayed {
    fn explicit(items: Vec<FeedItem>) -> Self {
        Self {
            guarantee: FeedGuarantee::EndsExplicitly,
            items,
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
        let items = self.items.clone().into_iter().map(Ok);
        let stream: FeedStream<'a> = Box::pin(futures_util::stream::iter(items));
        FeedPass::new(stream)
    }
}

fn delta(changes: FeedChanges) -> FeedItem {
    FeedItem::Changes(SyncKind::Delta, changes)
}

/// A first page: an arrival, a flag, a move, and a message destroyed.
fn first_page() -> Vec<FeedItem> {
    let changes = FeedChanges {
        changed: vec![message("m1"), message("m2")],
        patched: vec![flagged("m3"), moved("m4", "archive")],
        removed: vec![key("m5")],
        present: Vec::new(),
    };
    vec![delta(changes), FeedItem::Checkpoint(at("s2"))]
}

/// What happened between the pages: the first arrival is destroyed, the second flagged, the move
/// undone, and another message arrives.
fn second_page() -> Vec<FeedItem> {
    let changes = FeedChanges {
        changed: vec![message("m6")],
        patched: vec![flagged("m2"), moved("m4", "inbox")],
        removed: vec![key("m1")],
        present: Vec::new(),
    };
    vec![delta(changes), FeedItem::Checkpoint(at("s3"))]
}

fn exhausted(from: &str, to: &str) -> FeedItem {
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
    let feed = Replayed {
        guarantee: FeedGuarantee::ProgressOnly,
        items: vec![exhausted("s1", "s2")],
    };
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

#[tokio::test]
async fn a_pass_covers_only_the_folders_its_scope_lists() {
    let feed = Replayed::explicit(vec![exhausted("s1", "s2")]);
    let Ok(Collected::Finished(finished)) = read(&feed, &scope(), Some(&at("s1"))).await else {
        panic!("finishes");
    };
    assert!(finished.covers(&feed, &folder("inbox")));
    assert!(!finished.covers(&feed, &folder("archive")));
}

#[test]
fn a_message_listed_again_after_a_destroy_is_held() {
    let mut held = FeedChanges {
        patched: vec![flagged("m1")],
        removed: vec![key("m1"), key("m2")],
        ..FeedChanges::default()
    };
    held.absorb(FeedChanges {
        changed: vec![message("m1")],
        ..FeedChanges::default()
    });
    assert_eq!(ids(&held.changed), ["m1"]);
    assert_eq!(
        (held.patched.len(), &held.removed[..]),
        (0, &[key("m2")][..])
    );
}

#[test]
fn a_split_keeps_every_change_in_an_order_that_reads_back_whole() {
    let changes = || FeedChanges {
        changed: ["m1", "m2", "m3", "m4", "m5"].map(message).to_vec(),
        patched: vec![flagged("m5")],
        removed: vec![key("gone")],
        present: Vec::new(),
    };
    assert_eq!(changes().split(0), [changes()]);
    let items = changes().split(2);
    let sizes: Vec<(usize, usize)> = items
        .iter()
        .map(|item| (item.changed.len(), item.removed.len()))
        .collect();
    assert_eq!(sizes, [(2, 1), (2, 0), (1, 0)]);
    let mut whole = FeedChanges::default();
    for item in items {
        whole.absorb(item);
    }
    assert_eq!(whole, changes());
}
