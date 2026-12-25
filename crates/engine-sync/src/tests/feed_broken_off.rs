//! A pass over a feed that breaks off partway: whatever it had stored stands, the cursor is never
//! ahead of it, nothing is concluded from it, and the next pass reads the rest once more.

use engine_provider::{FeedChanges, FeedItem};

use super::{
    before_claim::Hook,
    feed_fake::{Feeding, Items, arrived, broken, checkpoint, email_scope, listed, said},
    feed_pass::{complete, exhausted, first, full, held, pass, rows, stored, unanswered_at},
    *,
};

/// `m3` arriving, and `m1` destroyed.
fn page() -> FeedItem {
    let FeedItem::Changes(kind, changes) = arrived(&["m3"]) else {
        unreachable!("changes");
    };
    let removed = vec![key("m1")];
    FeedItem::Changes(kind, FeedChanges { removed, ..changes })
}

/// What a store holds with the messages of [`page`] and no conclusion: the flag still shows.
fn after_a_page() -> Vec<(String, bool)> {
    rows(&[("m2", true), ("m3", false)])
}

type Shared = Arc<SqliteStore<ManualClock>>;

/// A feed read once, and the store that holds what it said, with an unanswered flag on `m2`.
async fn begun(clock: &ManualClock) -> (Feeding, Shared) {
    let p = Feeding::new([first()]);
    let store = unanswered_at(&p, clock.clone()).await;
    (p, Arc::new(store))
}

fn next(p: &Feeding, passes: impl IntoIterator<Item = Items>) {
    p.passes.lock().unwrap().extend(passes);
}

/// The cursor the last pass was asked from.
fn asked(p: &Feeding) -> Option<SyncState> {
    p.asked.lock().unwrap().last().unwrap().0.clone()
}

/// The messages of a page are stored before the checkpoint behind them. A pass that fails between
/// the two leaves the cursor before the page, and the next one reads the page again.
#[tokio::test]
async fn a_page_stored_without_its_checkpoint_is_read_again() {
    let (p, store) = begun(&clock()).await;
    next(
        &p,
        [
            broken(vec![page()]),
            said(vec![page(), checkpoint("2"), exhausted("1", "2")]),
        ],
    );
    assert!(!pass(&p, &store, full()).await.is_ok());
    assert_eq!(held(&store).await, after_a_page());
    assert_eq!(stored(&store).await.cursor().as_str(), "1");

    assert!(pass(&p, &store, full()).await.is_ok());
    assert_eq!(asked(&p), Some(SyncState::new("1")));
    assert_eq!(held(&store).await, rows(&[("m2", false), ("m3", false)]));
    assert_eq!(stored(&store).await.cursor().as_str(), "2");
}

/// Another worker takes the lease, which has run out, and gives it back.
fn stolen(store: &Shared, clock: &ManualClock) -> Hook {
    let (store, clock) = (store.clone(), clock.clone());
    Box::pin(async move {
        clock.advance(Duration::from_mins(2));
        let intruder = LeaseRequest::new(WorkerId::new("intruder"), Duration::from_mins(1));
        let scope = email_scope(&account());
        let claim = store.claim_sync_scope(account(), &scope, intruder).await;
        store
            .release_sync_scope(claim.unwrap().lease)
            .await
            .unwrap();
    })
}

fn then(mut items: Vec<FeedItem>, last: FeedItem) -> Vec<FeedItem> {
    items.push(last);
    items
}

/// A pass that lost its lease stores nothing more and concludes nothing. It begins again at the
/// cursor it had left, under a new lease, and that pass's end counts.
#[tokio::test]
async fn a_pass_that_loses_its_lease_begins_again_where_it_was() {
    let one = || vec![page(), checkpoint("2")];
    let listing = || listed(&["m3"], 1);
    let untouched = || rows(&[("m1", false), ("m2", true)]);
    let beside = || rows(&[("m1", false), ("m2", true), ("m3", false)]);
    // The lease is lost before the last item of each.
    for (lost_at, items, left, holds) in [
        ("a page", vec![page()], "1", untouched()),
        ("a checkpoint", one(), "1", after_a_page()),
        (
            "a second page",
            then(one(), arrived(&["m4"])),
            "2",
            after_a_page(),
        ),
        (
            "the end's cursor",
            then(one(), exhausted("1", "3")),
            "2",
            after_a_page(),
        ),
        (
            "the end",
            then(one(), exhausted("1", "2")),
            "2",
            after_a_page(),
        ),
        ("a page of a listing", vec![listing()], "1", untouched()),
        (
            "the end of a listing",
            vec![listing(), complete("2")],
            "1",
            beside(),
        ),
    ] {
        let clock = clock();
        let (p, store) = begun(&clock).await;
        let left_behind = {
            let store = store.clone();
            Box::pin(async move {
                assert_eq!(held(&store).await, holds, "{lost_at}");
                assert_eq!(stored(&store).await.cursor().as_str(), left, "{lost_at}");
            })
        };
        let last = items.len() - 1;
        let again = vec![page(), exhausted(left, "9")];
        next(
            &p,
            [
                // Read on past the refused commit, the pass would meet the failure.
                broken(items).before(last, stolen(&store, &clock)),
                said(again).before(0, left_behind),
            ],
        );
        let report = pass(&p, &store, full()).await;
        assert!(report.is_ok(), "{lost_at}: {report:?}");
        assert_eq!(asked(&p), Some(SyncState::new(left)), "{lost_at}");
        assert!(p.passes.lock().unwrap().is_empty(), "{lost_at}");
        let all = rows(&[("m2", false), ("m3", false)]);
        assert_eq!(held(&store).await, all, "{lost_at}");
        assert_eq!(stored(&store).await.cursor().as_str(), "9", "{lost_at}");
    }
}

/// A host that stops a pass drops its future between two commits of one page. The scope stays
/// held until the lease runs out; the next pass then reads the page again.
#[tokio::test]
async fn a_pass_dropped_partway_through_a_page_is_made_up_by_the_next() {
    let clock = clock();
    let (p, store) = begun(&clock).await;
    let (tell, reached) = tokio::sync::oneshot::channel();
    let hang = Box::pin(async move {
        tell.send(()).unwrap();
        std::future::pending::<()>().await;
    });
    let whole = || {
        vec![
            page(),
            arrived(&["m4"]),
            checkpoint("2"),
            exhausted("1", "2"),
        ]
    };
    next(&p, [said(whole()).before(1, hang), said(whole())]);
    tokio::select! {
        report = pass(&p, &store, full()) => panic!("the pass hangs: {report:?}"),
        told = reached => told.unwrap(),
    }
    assert_eq!(held(&store).await, after_a_page());
    assert_eq!(stored(&store).await.cursor().as_str(), "1");

    clock.advance(Duration::from_mins(2));
    assert!(pass(&p, &store, full()).await.is_ok());
    assert_eq!(asked(&p), Some(SyncState::new("1")));
    let all = rows(&[("m2", false), ("m3", false), ("m4", false)]);
    assert_eq!(held(&store).await, all);
    assert_eq!(stored(&store).await.cursor().as_str(), "2");
}
