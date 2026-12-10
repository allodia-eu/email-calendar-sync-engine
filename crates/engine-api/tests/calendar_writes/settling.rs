//! A write whose reconcile met a busy event scope is settled once that scope is free.
//!
//! The holder here reads the server **before** the write, then parks, then commits that
//! read: its cursor predates the write, so on its own it settles without it. The write's own
//! re-read was refused for the lease, so nothing but the engine remembering the debt brings
//! the store up to date, with no further call from the host.

use tokio::{sync::oneshot, task::JoinHandle};

use super::*;

/// A provider whose event fetch reads the server first and only then parks until released:
/// the read is the one a write can land after.
struct StaleRead {
    inner: CalendarServer,
    started: Mutex<Option<oneshot::Sender<()>>>,
    release: Mutex<Option<oneshot::Receiver<()>>>,
    /// Every read after the parked one fails.
    unreadable_after: bool,
    parked: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl Provider for StaleRead {
    fn connection_info(&self) -> ConnectionInfo {
        self.inner.connection_info()
    }

    fn mailbox_scope(&self, account: &AccountId) -> SyncScope {
        self.inner.mailbox_scope(account)
    }

    fn email_scope(&self, account: &AccountId) -> SyncScope {
        self.inner.email_scope(account)
    }
}

#[async_trait::async_trait]
impl CalendarSync for StaleRead {
    async fn sync_calendars(
        &self,
        account: &AccountId,
        cursor: Option<&SyncState>,
    ) -> ProviderResult<CalendarListing> {
        self.inner.sync_calendars(account, cursor).await
    }

    async fn sync_events(
        &self,
        account: &AccountId,
        calendar: &CalendarId,
        cursor: Option<&SyncState>,
        window: engine_core::time::Horizon,
    ) -> ProviderResult<ScopeSync<Event>> {
        let parked = self.parked.load(std::sync::atomic::Ordering::SeqCst);
        if parked && self.unreadable_after {
            return Err(ProviderError::retryable("the event fetch is down"));
        }
        let read = self
            .inner
            .sync_events(account, calendar, cursor, window)
            .await;
        if let Some(started) = self.started.lock().unwrap().take() {
            started.send(()).unwrap();
        }
        let release = self.release.lock().unwrap().take();
        if let Some(release) = release {
            let _ = release.await;
            self.parked.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        read
    }
}

impl engine_provider::MailboxWrites for StaleRead {}
#[async_trait::async_trait]
impl engine_provider::CalendarWrites for StaleRead {
    async fn create_event(
        &self,
        account: &AccountId,
        draft: &EventDraft,
    ) -> ProviderResult<EventWriteReceipt> {
        self.inner.create_event(account, draft).await
    }
}

/// How the pass holding the scope is run.
#[derive(Clone, Copy)]
enum Holder {
    Reconcile,
    FullSync,
}

/// Starts a pass over the event scope that has read the server and is parked.
async fn park(
    engine: &Arc<Engine>,
    server: &CalendarServer,
    holder: Holder,
    unreadable_after: bool,
) -> (oneshot::Sender<()>, JoinHandle<()>) {
    let (release, held) = oneshot::channel();
    let (started, wait) = oneshot::channel();
    let provider = StaleRead {
        inner: server.clone(),
        started: Mutex::new(Some(started)),
        release: Mutex::new(Some(held)),
        unreadable_after,
        parked: std::sync::atomic::AtomicBool::new(false),
    };
    let engine = Arc::clone(engine);
    let task = tokio::spawn(async move {
        match holder {
            Holder::Reconcile => {
                let work = CalendarId::try_from("work").unwrap();
                engine
                    .reconcile_calendar_events(&provider, &account(), &work)
                    .await
                    .map(drop)
            }
            Holder::FullSync => engine
                .sync_calendar(
                    &provider,
                    &account(),
                    horizon(),
                    &host_zone(),
                    &engine_api::IgnoreCommits,
                )
                .await
                .map(drop),
        }
        .unwrap();
    });
    wait.await.unwrap();
    (release, task)
}

async fn shared_engine(server: &CalendarServer) -> (Arc<Engine>, Event) {
    let (engine, base) = synced(server).await;
    (Arc::new(engine), base)
}

fn draft(uid: &str, title: &str) -> EventDraft {
    EventDraft::new(
        CalendarId::try_from("work").unwrap(),
        Uid::new(uid).unwrap(),
        title,
        at(14),
        at(15),
        "2026-07-14T10:00:00Z".parse().unwrap(),
    )
}

#[tokio::test]
async fn a_create_that_met_a_stale_sync_is_in_the_store_once_that_sync_ends() {
    for holder in [Holder::Reconcile, Holder::FullSync] {
        let server = CalendarServer::holding(seeded_event());
        let (engine, _) = shared_engine(&server).await;
        let (release, task) = park(&engine, &server, holder, false).await;

        let write = engine
            .create_calendar_event(
                &server,
                &account(),
                "create:evt-2",
                &draft("evt-2@test.local", "Retro"),
            )
            .await
            .unwrap();
        assert!(matches!(write.reconciled, Reconciled::Busy));
        assert_eq!(engine.events(&account()).await.unwrap().len(), 1);

        release.send(()).unwrap();
        task.await.unwrap();

        let stored = engine.events(&account()).await.unwrap();
        assert!(
            stored.iter().any(|e| e.id == write.write.event),
            "the created event must land without a further call"
        );
    }
}

#[tokio::test]
async fn a_move_that_met_a_stale_sync_is_in_the_store_once_that_sync_ends() {
    let server = CalendarServer::holding(seeded_event());
    let (engine, base) = shared_engine(&server).await;
    let (release, task) = park(&engine, &server, Holder::Reconcile, false).await;

    let write = engine
        .patch_calendar_event(
            &server,
            &account(),
            "patch:evt-1:rev1",
            &base,
            PatchTarget::Series,
            EventPatch::new("2026-07-14T10:00:00Z".parse().unwrap()).start(at(11)),
        )
        .await
        .unwrap();
    assert!(matches!(write.reconciled, Reconciled::Busy));
    assert_eq!(engine.events(&account()).await.unwrap()[0].start, at(9));

    release.send(()).unwrap();
    task.await.unwrap();

    let stored = engine.events(&account()).await.unwrap().remove(0);
    assert_eq!(stored.start, at(11));
    assert_eq!(stored.revisions.etag, Some(ETag::new("\"srv-2\"")));
    let occurrences = engine
        .occurrences_in(&account(), march_first())
        .await
        .unwrap();
    assert_eq!(occurrences.len(), 1, "the moved event must not ghost");
}

#[tokio::test]
async fn a_delete_that_met_a_stale_sync_is_in_the_store_once_that_sync_ends() {
    let server = CalendarServer::holding(seeded_event());
    let (engine, base) = shared_engine(&server).await;
    let (release, task) = park(&engine, &server, Holder::FullSync, false).await;

    let deleted = engine
        .delete_calendar_event(
            &server,
            &account(),
            "delete:evt-1",
            None,
            &EventDeletion::of(&base),
        )
        .await
        .unwrap();
    assert!(matches!(deleted.reconciled, Reconciled::Busy));
    assert_eq!(engine.events(&account()).await.unwrap().len(), 1);

    release.send(()).unwrap();
    task.await.unwrap();

    assert_eq!(engine.events(&account()).await.unwrap().len(), 0);
}

#[tokio::test]
async fn two_writes_during_one_stale_sync_both_land() {
    let server = CalendarServer::holding(seeded_event());
    let (engine, _) = shared_engine(&server).await;
    let (release, task) = park(&engine, &server, Holder::Reconcile, false).await;

    for n in 2..4 {
        let write = engine
            .create_calendar_event(
                &server,
                &account(),
                &format!("create:evt-{n}"),
                &draft(&format!("evt-{n}@test.local"), "Retro"),
            )
            .await
            .unwrap();
        assert!(matches!(write.reconciled, Reconciled::Busy));
    }

    release.send(()).unwrap();
    task.await.unwrap();

    assert_eq!(engine.events(&account()).await.unwrap().len(), 3);
}

#[tokio::test]
async fn a_settling_read_that_fails_ends_the_pass_that_ran_it_without_looping() {
    let server = CalendarServer::holding(seeded_event());
    let (engine, _) = shared_engine(&server).await;
    let (release, task) = park(&engine, &server, Holder::Reconcile, true).await;

    engine
        .create_calendar_event(
            &server,
            &account(),
            "create:evt-2",
            &draft("evt-2@test.local", "Retro"),
        )
        .await
        .unwrap();
    release.send(()).unwrap();
    task.await.unwrap();
    assert_eq!(engine.events(&account()).await.unwrap().len(), 1);

    // The debt was dropped with the failed read; the next ordinary sync brings the event.
    engine
        .reconcile_calendar_events(&server, &account(), &CalendarId::try_from("work").unwrap())
        .await
        .unwrap();
    assert_eq!(engine.events(&account()).await.unwrap().len(), 2);
}

#[tokio::test]
async fn a_write_with_a_free_scope_reconciles_at_once_and_leaves_no_debt() {
    let server = CalendarServer::holding(seeded_event());
    let (engine, _) = shared_engine(&server).await;

    let write = engine
        .create_calendar_event(
            &server,
            &account(),
            "create:evt-2",
            &draft("evt-2@test.local", "Retro"),
        )
        .await
        .unwrap();
    assert!(matches!(write.reconciled, Reconciled::Applied(_)));
    assert_eq!(engine.events(&account()).await.unwrap().len(), 2);
}

#[tokio::test]
async fn a_write_whose_own_read_holds_the_scope_settles_the_write_that_met_it() {
    // W1's post-write read is slow and holds the scope; W2 lands meanwhile and owes. W1's read
    // began before W2, so only W1 ending its call by settling brings W2 in.
    let server = CalendarServer::holding(seeded_event());
    let (engine, _) = shared_engine(&server).await;
    let (release, held) = oneshot::channel();
    let (started, wait) = oneshot::channel();
    let slow = StaleRead {
        inner: server.clone(),
        started: Mutex::new(Some(started)),
        release: Mutex::new(Some(held)),
        unreadable_after: false,
        parked: std::sync::atomic::AtomicBool::new(false),
    };
    let first = {
        let engine = Arc::clone(&engine);
        tokio::spawn(async move {
            engine
                .create_calendar_event(
                    &slow,
                    &account(),
                    "create:evt-2",
                    &draft("evt-2@test.local", "One"),
                )
                .await
                .unwrap()
        })
    };
    wait.await.unwrap();

    let second = engine
        .create_calendar_event(
            &server,
            &account(),
            "create:evt-3",
            &draft("evt-3@test.local", "Two"),
        )
        .await
        .unwrap();
    assert!(matches!(second.reconciled, Reconciled::Busy));

    release.send(()).unwrap();
    first.await.unwrap();
    assert_eq!(engine.events(&account()).await.unwrap().len(), 3);
}
