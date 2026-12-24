//! What a prune leaves the store claiming: no more than it kept, through the public store.

use engine_core::{
    ids::{AccountId, MailboxId},
    mail::{ListStart, Message},
    membership::Memberships,
    sync::{
        JmapDataType, MailboxWindows, StampedCursor, SyncScope, SyncState, SyncWindow, Widening,
    },
};
use engine_store::{
    ApplyBatch, DerivedWrite, HeldMail, LeaseRequest, MailAfter, MailPlace, ManualClock, Store,
    StoreError, SyncClaim, WorkerId, contract::commit_mail,
};

use crate::SqliteStore;

fn store() -> SqliteStore<ManualClock> {
    let clock = ManualClock::new("2026-06-01T12:00:00Z".parse().unwrap());
    SqliteStore::open_in_memory(clock).unwrap()
}

fn account() -> AccountId {
    "a".try_into().unwrap()
}

fn mailbox(id: &str) -> MailboxId {
    id.try_into().unwrap()
}

fn since(date: &str) -> SyncWindow {
    SyncWindow::since(date.parse().unwrap())
}

fn jmap() -> SyncScope {
    SyncScope::JmapType {
        account: account(),
        data_type: JmapDataType::Email,
    }
}

fn folder(id: &str) -> SyncScope {
    SyncScope::ImapMailbox {
        account: account(),
        mailbox: mailbox(id),
    }
}

fn message(key: &str, mailbox_id: &str, arrival: &str) -> Message {
    let filed = Memberships::of_one(mailbox(mailbox_id));
    let mut message = Message::new(key.try_into().unwrap(), filed);
    message.received_at = Some(arrival.parse().unwrap());
    message
}

/// The keys listed of `id`, and the day the store says it holds it from.
async fn held(store: &SqliteStore<ManualClock>, id: &str) -> (Vec<String>, Option<String>) {
    let place = MailPlace {
        account: account(),
        mailbox: mailbox(id),
        start: ListStart::Top,
    };
    match store.mail_after(&[place], 10).await.unwrap().remove(0) {
        HeldMail::Held { rows, since, .. } => (
            rows.iter()
                .map(|row| row.mail.key.as_str().to_owned())
                .collect(),
            since.map(|since| since.to_string()),
        ),
        other => panic!("a pass has finished: {other:?}"),
    }
}

fn start_of(day: &str) -> String {
    format!("{day}T00:00:00Z")
}

/// Synced whole, then pruned: the store speaks for the days it kept, by mailbox, and a sync that
/// asks for more is told what to fetch.
#[tokio::test]
async fn a_pruned_account_claims_what_was_kept_and_no_more() {
    let store = store();
    let mail = vec![
        message("new", "inbox", "2026-05-02T09:00:00Z"),
        message("old", "inbox", "2025-05-02T09:00:00Z"),
        message("sent-old", "sent", "2025-05-02T09:00:00Z"),
        message("sent-older", "sent", "2023-05-02T09:00:00Z"),
    ];
    commit_mail(&store, &jmap(), mail, Some(&SyncState::new("s1"))).await;
    assert_eq!(held(&store, "inbox").await.1, None);

    let windows =
        MailboxWindows::new(since("2026-04-01")).deepen(mailbox("sent"), since("2024-01-01"));
    let report = store
        .prune_account_mail_outside_window(&account(), windows.clone())
        .await
        .unwrap();
    assert_eq!(report.messages_removed, 2);
    assert_eq!(
        held(&store, "inbox").await,
        (vec!["new".to_owned()], Some(start_of("2026-04-01")))
    );
    assert_eq!(
        held(&store, "sent").await,
        (vec!["sent-old".to_owned()], Some(start_of("2024-01-01")))
    );

    let stored = store
        .load_sync_state(account(), &jmap())
        .await
        .unwrap()
        .unwrap();
    let stored = StampedCursor::parse(stored);
    assert_eq!(
        stored.cursor().as_str(),
        "s1",
        "the next delta goes on from it"
    );
    assert_eq!(stored.covered(), &windows);
    assert!(Widening::new(windows, MailboxWindows::default()).is_some());
}

/// A folder of its own scope is held to its own window, and one that already held less keeps
/// what it said.
#[tokio::test]
async fn a_folders_own_scope_is_narrowed_to_its_own_window() {
    let store = store();
    let end = |window: SyncWindow| {
        StampedCursor::new(SyncState::new("c"), MailboxWindows::new(window)).to_state()
    };
    for (id, window) in [
        ("inbox", SyncWindow::full()),
        ("sent", SyncWindow::full()),
        ("shallow", since("2026-05-01")),
    ] {
        commit_mail(&store, &folder(id), vec![], Some(&end(window))).await;
    }
    let windows =
        MailboxWindows::new(since("2026-04-01")).deepen(mailbox("sent"), since("2024-01-01"));
    store
        .prune_account_mail_outside_window(&account(), windows)
        .await
        .unwrap();
    for (id, day) in [
        ("inbox", "2026-04-01"),
        ("sent", "2024-01-01"),
        ("shallow", "2026-05-01"),
    ] {
        assert_eq!(held(&store, id).await.1, Some(start_of(day)), "{id}");
        let stored = store.load_sync_state(account(), &folder(id)).await.unwrap();
        assert_eq!(stored, Some(end(since(day))), "{id}");
    }
}

/// A pass that was running when the mail was pruned cannot write its own depth back.
#[tokio::test]
async fn a_pass_running_over_a_prune_is_refused() {
    let store = store();
    commit_mail(&store, &jmap(), vec![], Some(&SyncState::new("s1"))).await;
    let ask = || {
        LeaseRequest::new(
            WorkerId::new("worker"),
            core::time::Duration::from_secs(300),
        )
    };
    let claim = store
        .claim_sync_scope(account(), &jmap(), ask())
        .await
        .unwrap();
    store
        .prune_account_mail_outside_window(&account(), since("2026-04-01"))
        .await
        .unwrap();

    let update = engine_core::sync::SyncUpdate::<Message>::delta(vec![], vec![]);
    let (derived, deeper) = (DerivedWrite::empty(), SyncState::new("s2"));
    let batch = ApplyBatch::new(&update, &derived, &[], &deeper);
    let refused = store.apply_sync_update(&claim.lease, batch).await;
    assert!(
        matches!(refused, Err(StoreError::StaleLease)),
        "{refused:?}"
    );
    assert_eq!(held(&store, "inbox").await.1, Some(start_of("2026-04-01")));
    // The scope is free for the pass that follows.
    store
        .claim_sync_scope(account(), &jmap(), ask())
        .await
        .unwrap();
}

/// The mail `cursor` was committed with, and a pass that holds the scope.
async fn claimed(
    store: &SqliteStore<ManualClock>,
    cursor: Option<&SyncState>,
    mail: Vec<Message>,
) -> SyncClaim {
    commit_mail(store, &jmap(), mail, cursor).await;
    let ttl = core::time::Duration::from_secs(300);
    let ask = LeaseRequest::new(WorkerId::new("worker"), ttl);
    store
        .claim_sync_scope(account(), &jmap(), ask)
        .await
        .unwrap()
}

/// Whether the pass that holds `claim` can still commit.
async fn goes_on(store: &SqliteStore<ManualClock>, claim: &SyncClaim) -> bool {
    let update = engine_core::sync::SyncUpdate::<Message>::delta(vec![], vec![]);
    let (derived, next) = (DerivedWrite::empty(), SyncState::new("s2"));
    let batch = ApplyBatch::new(&update, &derived, &[], &next);
    match store.apply_sync_update(&claim.lease, batch).await {
        Ok(_) => true,
        Err(StoreError::StaleLease) => false,
        Err(other) => panic!("{other}"),
    }
}

async fn stored(store: &SqliteStore<ManualClock>) -> Option<SyncState> {
    store.load_sync_state(account(), &jmap()).await.unwrap()
}

async fn prune(store: &SqliteStore<ManualClock>, windows: impl Into<MailboxWindows>) -> usize {
    let account = account();
    let report = store.prune_account_mail_outside_window(&account, windows);
    report.await.unwrap().messages_removed
}

/// A host may prune at every launch: where there is nothing to do, nobody is stopped.
#[tokio::test]
async fn a_prune_with_nothing_to_do_leaves_a_running_pass_be() {
    let store = store();
    let april = MailboxWindows::new(since("2026-04-01"));
    let end = StampedCursor::new(SyncState::new("s1"), april.clone()).to_state();
    let kept = vec![message("new", "inbox", "2026-05-02T09:00:00Z")];
    let claim = claimed(&store, Some(&end), kept).await;
    assert_eq!(prune(&store, april).await, 0);
    assert_eq!(stored(&store).await, Some(end));
    assert!(goes_on(&store, &claim).await);
}

/// A pass that is refused looks at whether the cursor is the one it left. It must not be, although
/// the depth is.
#[tokio::test]
async fn a_prune_that_drops_mail_at_the_same_depth_still_changes_the_record() {
    let store = store();
    let april = MailboxWindows::new(since("2026-04-01"));
    let end = StampedCursor::new(SyncState::new("s1"), april.clone()).to_state();
    let older = |key: &str| vec![message(key, "inbox", "2026-03-02T09:00:00Z")];
    let claim = claimed(&store, Some(&end), older("old")).await;
    assert_eq!(prune(&store, april.clone()).await, 1);
    assert!(!goes_on(&store, &claim).await);
    let now = stored(&store).await.unwrap();
    assert_ne!(now, end);
    let now = StampedCursor::parse(now);
    assert_eq!((now.covered(), now.cursor().as_str()), (&april, "s1"));
}

/// A widening killed half-way, and a host that prunes to its own window at the next launch: the
/// band goes on where it was. The window's floor may have moved on a day by then.
#[tokio::test]
async fn a_widening_outlives_a_prune_to_the_window_it_widens_to() {
    for (day, floor) in [("2025-06-01", None), ("2025-06-02", Some("2025-06-02"))] {
        let store = store();
        let covered = MailboxWindows::new(since("2026-04-01"));
        let widening = StampedCursor::new(SyncState::new("half"), covered.clone())
            .widening_to(MailboxWindows::new(since("2025-06-01")))
            .band_begun();
        let mail = vec![message("band", "inbox", "2025-09-02T09:00:00Z")];
        commit_mail(&store, &jmap(), mail, Some(&widening.to_state())).await;
        assert_eq!(prune(&store, since(day)).await, 0);
        let left = StampedCursor::parse(stored(&store).await.unwrap());
        assert_eq!(left.covered(), &covered);
        let target = MailboxWindows::new(since(floor.unwrap_or("2025-06-01")));
        assert_eq!(left.target(), Some(&target));
        assert!(left.is_band_begun());
        assert_eq!(left.cursor().as_str(), "half");
    }
}

/// A first pass has stored mail and no cursor yet. It has to be stopped, or it would record a
/// depth whose mail was dropped behind it.
#[tokio::test]
async fn a_first_pass_is_refused_when_its_mail_is_dropped() {
    let store = store();
    let old = vec![message("old", "inbox", "2025-05-02T09:00:00Z")];
    let claim = claimed(&store, None, old).await;
    assert_eq!(prune(&store, since("2026-04-01")).await, 1);
    assert_eq!(stored(&store).await, None);
    assert!(!goes_on(&store, &claim).await);
}
