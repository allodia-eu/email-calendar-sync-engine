//! A pass read step by step ends in the same verdict as one collected whole, and hands on
//! everything it saw before that.

use engine_core::{
    sync::SyncWindow,
    time::{CalendarDate, UtcDateTime},
};

use super::*;
use crate::{
    Collected, ListedAfter, PassOutcome, RAW_STATE_FEED,
    collected::tests::{Replayed, exhausted, first_page, second_page},
    feed_test_support::{at, folder, key, read, read_within, scope},
};

fn whole() -> MailboxWindows {
    MailboxWindows::new(SyncWindow::full())
}

/// Every step of a pass from `s1` over the whole scope, up to and with its last.
async fn steps(feed: &Replayed) -> Result<Vec<PagedStep>, PassFailure> {
    steps_within(feed, whole()).await
}

async fn steps_within(
    feed: &Replayed,
    window: MailboxWindows,
) -> Result<Vec<PagedStep>, PassFailure> {
    let (scope, from) = (scope(), at("s1"));
    let mut pass = PagedPass::start(feed, &scope, Some(&from), window, FeedTuning::default());
    let mut steps = Vec::new();
    loop {
        steps.push(pass.next().await?);
        let last = steps.last();
        if let Some(PagedStep::Finished(_) | PagedStep::Unfinished(_)) = last {
            return Ok(steps);
        }
    }
}

async fn verdict(feed: &Replayed) -> PagedStep {
    steps(feed).await.expect("the pass ends").pop().unwrap()
}

#[tokio::test]
async fn the_steps_are_the_items_of_the_feed_as_they_came() {
    let mut items = first_page();
    items.extend(second_page());
    items.push(exhausted("s1", "s3"));
    let steps = steps(&Replayed::explicit(items.clone())).await.unwrap();
    assert_eq!(steps.len(), items.len());
    for (step, item) in steps.iter().zip(&items) {
        match (step, item) {
            (PagedStep::Changes(kind, step), FeedItem::Changes(asked, item)) => {
                assert_eq!((kind, step), (asked, item));
            }
            (PagedStep::Checkpoint(step), FeedItem::Checkpoint(item)) => assert_eq!(step, item),
            (PagedStep::Finished(proof), FeedItem::End(_)) => {
                assert_eq!(proof.coverage(), &Coverage::Since(at("s1")));
                assert_eq!(proof.to(), &at("s3"));
            }
            other => panic!("out of step: {other:?}"),
        }
    }
}

fn every_outcome() -> Vec<PassOutcome> {
    let mut all = vec![
        PassOutcome::Progress { at: at("s3") },
        PassOutcome::CutShort { at: at("s3") },
        PassOutcome::Exhausted {
            from: at("s1"),
            to: at("s3"),
        },
    ];
    for after in [ListedAfter::NoCheckpoint, ListedAfter::LostCheckpoint] {
        all.push(PassOutcome::Listed {
            at: at("s3"),
            after,
        });
    }
    for fell_back in [false, true] {
        all.push(PassOutcome::Complete {
            to: at("s3"),
            window: whole(),
            fell_back,
        });
    }
    all
}

/// The two readers of a feed share one rule, for every level and outcome.
#[tokio::test]
async fn a_paged_pass_and_a_collected_one_come_to_the_same_verdict() {
    for guarantee in [
        FeedGuarantee::EndsExplicitly,
        FeedGuarantee::ProgressOnly,
        FeedGuarantee::MayLag,
    ] {
        for outcome in every_outcome() {
            let told = format!("{guarantee:?} {outcome:?}");
            let items = [first_page(), vec![FeedItem::End(outcome)]].concat();
            let feed = Replayed::explicit(items).proving(guarantee);
            let collected = read(&feed, &scope(), Some(&at("s1"))).await.unwrap();
            match (verdict(&feed).await, collected) {
                (PagedStep::Finished(paged), Collected::Finished(whole)) => {
                    assert_eq!(paged.coverage(), whole.coverage(), "{told}");
                    assert_eq!(paged.to(), whole.to(), "{told}");
                }
                (PagedStep::Unfinished(paged), Collected::Unfinished(whole)) => {
                    let paged = (paged.resume(), paged.why());
                    assert_eq!(paged, (whole.resume(), whole.why()), "{told}");
                }
                other => panic!("{told}: {other:?}"),
            }
        }
    }
}

/// A server that may answer behind its own writes proves nothing by an end, of either kind, and
/// what it listed is no present set to delete by.
#[tokio::test]
async fn a_feed_that_may_lag_finishes_nothing() {
    assert!(!FeedGuarantee::MayLag.proves_absence());
    let mut why = Vec::new();
    for outcome in every_outcome() {
        let feed = Replayed::explicit(vec![FeedItem::End(outcome)]);
        let PagedStep::Unfinished(part) = verdict(&feed.proving(FeedGuarantee::MayLag)).await
        else {
            panic!("nothing is proven");
        };
        assert_eq!(part.resume(), &at("s3"));
        why.push(part.why());
    }
    let (first, lost) = (ListedAfter::NoCheckpoint, ListedAfter::LostCheckpoint);
    assert_eq!(
        why,
        [
            Stopped::Unproven,
            Stopped::CutShort,
            Stopped::MayLag,
            Stopped::Listed(first),
            Stopped::Listed(lost),
            Stopped::Listed(first),
            Stopped::Listed(lost),
        ]
    );
}

#[tokio::test]
async fn a_bare_end_is_unfinished_behind_a_checkpoint_and_a_failure_without_one() {
    let PagedStep::Unfinished(part) = verdict(&Replayed::explicit(first_page())).await else {
        panic!("a bare end finishes nothing");
    };
    assert_eq!(
        (part.resume(), part.why()),
        (&at("s2"), Stopped::Interrupted)
    );
    let empty = steps(&Replayed::explicit(Vec::new())).await;
    let nowhere = matches!(empty, Err(PassFailure::Interrupted { last: None }));
    assert!(nowhere, "{empty:?}");
}

#[tokio::test]
async fn a_failure_is_handed_on_behind_what_arrived() {
    let feed = Replayed::throttled_after(first_page());
    let (scope, from) = (scope(), at("s1"));
    let mut pass = PagedPass::start(&feed, &scope, Some(&from), whole(), FeedTuning::default());
    assert!(matches!(pass.next().await, Ok(PagedStep::Changes(..))));
    assert!(matches!(pass.next().await, Ok(PagedStep::Checkpoint(_))));
    assert!(matches!(pass.next().await, Err(PassFailure::Failed(_))));
}

/// A checkpoint of a scope nobody asked for.
fn elsewhere() -> Checkpoint {
    Checkpoint::new(
        FeedScope::new(scope().scope().clone(), RAW_STATE_FEED + 1),
        at("s2").state().clone(),
    )
}

/// Neither a checkpoint nor an end of another scope, nor the end of another delta, is handed on.
#[tokio::test]
async fn an_answer_for_another_scope_or_baseline_is_refused() {
    for item in [
        FeedItem::Checkpoint(elsewhere()),
        FeedItem::End(PassOutcome::CutShort { at: elsewhere() }),
        FeedItem::End(PassOutcome::Exhausted {
            from: at("s1"),
            to: elsewhere(),
        }),
        exhausted("s9", "s2"),
    ] {
        let answer = steps(&Replayed::explicit(vec![item])).await;
        assert!(matches!(answer, Err(PassFailure::Failed(_))), "{answer:?}");
    }
    let broken = Replayed::failing_after(Vec::new(), || PassFailure::Interrupted {
        last: Some(elsewhere()),
    });
    let answer = steps(&broken).await;
    assert!(matches!(answer, Err(PassFailure::Failed(_))), "{answer:?}");
}

/// A caller that asks again after a failure gets that failure: neither the place the pass was
/// refused for, nor the end the stream still holds behind it.
#[tokio::test]
async fn a_pass_that_failed_stays_failed() {
    let refused = Replayed::explicit(vec![
        FeedItem::Checkpoint(elsewhere()),
        exhausted("s1", "s3"),
    ]);
    let throttled = Replayed::throttled_after(first_page());
    let interrupted = Replayed::explicit(Vec::new());
    for (feed, before) in [(refused, 0), (throttled, 2), (interrupted, 0)] {
        let (scope, from) = (scope(), at("s1"));
        let mut pass = PagedPass::start(&feed, &scope, Some(&from), whole(), FeedTuning::default());
        for _ in 0..before {
            pass.next().await.unwrap();
        }
        let first = pass.next().await.unwrap_err();
        for _ in 0..2 {
            let again = pass.next().await.unwrap_err();
            assert_eq!(again.to_string(), first.to_string());
            let class = |failure: &PassFailure| match failure {
                PassFailure::Failed(error) => Some((error.class(), error.retry_after())),
                PassFailure::InvalidCursor | PassFailure::Interrupted { .. } => None,
            };
            assert_eq!(class(&again), class(&first));
        }
    }
}

/// A present set complete for another window than asked would have the mail between the two
/// deleted, and the deeper window taken as read. Neither reader hands one on.
#[tokio::test]
async fn a_snapshot_of_another_window_is_refused() {
    let since = |month| SyncWindow::since(CalendarDate::new(2026, month, 1).unwrap());
    let april = MailboxWindows::new(since(4));
    let deeper = april.clone().deepen(folder("inbox"), since(1));
    let windows = [whole(), april, deeper];
    for answered in &windows {
        let feed = Replayed::explicit(vec![FeedItem::End(PassOutcome::Complete {
            to: at("s9"),
            window: answered.clone(),
            fell_back: false,
        })]);
        for asked in &windows {
            let told = format!("asked {asked:?}, answered {answered:?}");
            let paged = steps_within(&feed, asked.clone()).await;
            let collected = read_within(&feed, &scope(), Some(&at("s1")), asked.clone()).await;
            if asked == answered {
                assert!(matches!(collected, Ok(Collected::Finished(_))), "{told}");
                assert!(
                    matches!(paged.unwrap()[..], [PagedStep::Finished(_)]),
                    "{told}"
                );
            } else {
                assert!(matches!(collected, Err(PassFailure::Failed(_))), "{told}");
                assert!(matches!(paged, Err(PassFailure::Failed(_))), "{told}");
            }
        }
    }
}

/// The proof a pass over `window` ends in.
async fn finished(feed: &Replayed, window: &MailboxWindows) -> FinishedPages {
    let last = steps_within(feed, window.clone()).await.unwrap().pop();
    match last {
        Some(PagedStep::Finished(proof)) => proof,
        other => panic!("a complete snapshot finishes: {other:?}"),
    }
}

#[tokio::test]
async fn a_paged_proof_covers_what_a_collected_one_does() {
    let inbox = folder("inbox");
    let april = SyncWindow::since(CalendarDate::new(2026, 4, 1).unwrap());
    let april = MailboxWindows::new(april);
    let received = |at: &str| at.parse::<UtcDateTime>().unwrap();
    let complete = FeedItem::End(PassOutcome::Complete {
        to: at("s9"),
        window: april.clone(),
        fell_back: true,
    });
    let feed = Replayed::explicit(vec![complete.clone()]);
    let proof = finished(&feed, &april).await;
    let inside = received("2026-04-02T00:00:00Z");
    let before = received("2026-03-01T00:00:00Z");
    assert!(proof.covers(&feed, &inbox, Some(inside)));
    assert!(!proof.covers(&feed, &inbox, Some(before)));
    assert!(!proof.covers(&feed, &folder("archive"), Some(inside)));

    let unreadable = FeedChanges {
        unreadable: vec![key("m1")],
        ..FeedChanges::default()
    };
    let withheld = FeedChanges {
        withheld: vec![key("m1")],
        ..FeedChanges::default()
    };
    for unread in [unreadable, withheld] {
        let feed = Replayed::explicit(vec![
            FeedItem::Changes(SyncKind::Snapshot, unread),
            complete.clone(),
        ]);
        let proof = finished(&feed, &april).await;
        assert!(!proof.covers(&feed, &inbox, Some(inside)));
    }
}

/// The total rides on every part of a split, and the last one said is the pass's. It is no change.
#[test]
fn a_total_is_carried_and_is_no_change() {
    let counted = |total, ids: &[&str]| FeedChanges {
        changed: ids
            .iter()
            .map(|id| crate::feed_test_support::message(id))
            .collect(),
        total,
        ..FeedChanges::default()
    };
    let parts = counted(Some(9), &["m1", "m2", "m3"]).split(2);
    let totals: Vec<Option<usize>> = parts.iter().map(|part| part.total).collect();
    assert_eq!(totals, [Some(9), Some(9)]);

    let mut net = crate::NetChanges::default();
    for said in [Some(9), Some(8), None] {
        assert!(counted(said, &[]).is_empty());
        net.absorb(counted(said, &[]));
    }
    assert_eq!(net.into_changes().total, Some(8));
}
