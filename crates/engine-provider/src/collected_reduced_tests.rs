//! A pass read for what a host keeps of each message comes to the same as one read whole.

use engine_core::sync::SyncWindow;

use super::{
    tests::{Replayed, exhausted, first_page, second_page},
    *,
};
use crate::feed_test_support::{at, message, read, scope};

/// Read keeping the ids, with how many messages arrived in all.
async fn ids(feed: &Replayed) -> (Result<Collected<String>, Box<ReadFailure<String>>>, usize) {
    let mut arrived = 0;
    let keep = |message: Message| {
        arrived += 1;
        message.id.key().as_str().to_owned()
    };
    let (window, tuning) = (
        MailboxWindows::new(SyncWindow::full()),
        FeedTuning::default(),
    );
    let from = at("s1");
    let pass = Collected::read_reduced(feed, &scope(), Some(&from), window, tuning, keep).await;
    (pass, arrived)
}

/// The two pages, with the second page's arrival listed again.
fn pages() -> Vec<FeedItem> {
    let again = FeedChanges {
        changed: vec![message("m6")],
        ..FeedChanges::default()
    };
    let again = FeedItem::Changes(crate::SyncKind::Delta, again);
    [first_page(), second_page(), vec![again]].concat()
}

#[tokio::test]
async fn a_reduced_pass_is_netted_and_proved_like_a_whole_one() {
    let feed = Replayed::explicit([pages(), vec![exhausted("s1", "s3")]].concat());
    let Ok(Collected::Finished(whole)) = read(&feed, &scope(), Some(&at("s1"))).await else {
        panic!("the pass reached its end");
    };
    let (Ok(Collected::Finished(reduced)), arrived) = ids(&feed).await else {
        panic!("the pass reached its end");
    };
    assert_eq!(reduced.coverage(), whole.coverage());
    assert_eq!(reduced.to(), whole.to());
    let inbox = crate::feed_test_support::folder("inbox");
    assert!(reduced.covers(&feed, &inbox, None));
    // `m1` arrived and was destroyed, and `m6` arrived twice.
    assert_eq!(arrived, 4);
    let (reduced, whole) = (reduced.into_changes(), whole.into_changes());
    assert_eq!(reduced.changed, ["m2", "m6"]);
    let kept: Vec<&str> = whole.changed.iter().map(|m| m.id.key().as_str()).collect();
    assert_eq!(reduced.changed, kept);
    assert_eq!(
        (reduced.patched, reduced.removed, reduced.present),
        (whole.patched, whole.removed, whole.present)
    );
}

#[tokio::test]
async fn what_an_unfinished_or_failed_pass_saw_is_handed_over_by_value() {
    let cut = FeedItem::End(PassOutcome::CutShort { at: at("s3") });
    let (Ok(Collected::Unfinished(part)), _) =
        ids(&Replayed::explicit([pages(), vec![cut]].concat())).await
    else {
        panic!("not whole");
    };
    assert_eq!((part.why(), part.resume()), (Stopped::CutShort, &at("s3")));
    let (Err(failed), _) = ids(&Replayed::throttled_after(pages())).await else {
        panic!("the feed failed");
    };
    let reached = failed.reached.expect("two checkpoints");
    assert_eq!(reached.resume(), &at("s3"));
    let seen = part.into_seen();
    assert_eq!(seen, reached.into_seen());
    let parts = seen.clone().into_parts();
    assert_eq!(parts.messages, ["m2", "m6"]);
    assert_eq!(parts.state_changes, seen.state_changes());
    assert_eq!(parts.destroyed, seen.destroyed());
    assert_eq!(parts.destroyed.len(), 2);
    assert_eq!(parts.unreadable, []);
}
