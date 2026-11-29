//! The word a host draws an account's calendars on: [`SyncObserver::calendar_list_synced`],
//! reported once the list is stored and before a single calendar's events are asked for.

use super::*;

/// Records each report, and how many calendars' events the provider had been asked for when it
/// came.
struct Listed<'a> {
    provider: &'a FakeDav,
    reports: Mutex<Vec<(AccountId, Vec<CalendarId>, usize)>>,
}

impl<'a> Listed<'a> {
    fn new(provider: &'a FakeDav) -> Self {
        Self {
            provider,
            reports: Mutex::new(Vec::new()),
        }
    }

    fn reports(&self) -> Vec<(AccountId, Vec<CalendarId>, usize)> {
        self.reports.lock().unwrap().clone()
    }
}

impl SyncObserver for Listed<'_> {
    fn committed(&self, _commit: &crate::SyncCommit<'_>) {}

    fn calendar_list_synced(&self, account: &AccountId, calendars: &[Calendar]) {
        let fetched = self.provider.fetched.lock().unwrap().len();
        self.reports.lock().unwrap().push((
            account.clone(),
            calendars
                .iter()
                .map(|calendar| calendar.id.clone())
                .collect(),
            fetched,
        ));
    }
}

async fn sync_observed(
    provider: &FakeDav,
    store: &SqliteStore<ManualClock>,
    observer: &Listed<'_>,
) {
    sync_calendar(
        provider,
        store,
        &account(),
        worker(),
        Duration::from_mins(1),
        horizon("2026-03-01T00:00:00Z", "2026-04-01T00:00:00Z"),
        &zone(),
        observer,
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn the_stored_list_is_reported_before_any_events_are_fetched() {
    let provider = FakeDav::with(&[("home", "t1", &[("e1", 2)]), ("work", "t1", &[("e2", 3)])]);
    let store = SqliteStore::open_in_memory(clock()).unwrap();
    let observer = Listed::new(&provider);

    sync_observed(&provider, &store, &observer).await;

    assert_eq!(
        observer.reports(),
        vec![(account(), vec![cal("home"), cal("work")], 0)],
        "one report, naming both calendars, before either calendar's events were asked for"
    );
    assert_eq!(
        provider.take_fetched().len(),
        2,
        "the events still synced after it"
    );
}

#[tokio::test]
async fn a_calendar_that_left_the_list_is_not_reported() {
    let provider = FakeDav::with(&[("home", "t1", &[]), ("work", "t1", &[])]);
    let store = SqliteStore::open_in_memory(clock()).unwrap();
    sync_observed(&provider, &store, &Listed::new(&provider)).await;
    provider.remove("work");

    let observer = Listed::new(&provider);
    provider.take_fetched();
    sync_observed(&provider, &store, &observer).await;

    assert_eq!(observer.reports(), vec![(account(), vec![cal("home")], 0)]);
}

#[tokio::test]
async fn a_list_that_cannot_be_fetched_reports_nothing() {
    let provider = FakeDav::with(&[("home", "t1", &[])]);
    provider.fail_list();
    let store = SqliteStore::open_in_memory(clock()).unwrap();
    let observer = Listed::new(&provider);

    let result = sync_calendar(
        &provider,
        &store,
        &account(),
        worker(),
        Duration::from_mins(1),
        horizon("2026-03-01T00:00:00Z", "2026-04-01T00:00:00Z"),
        &zone(),
        &observer,
    )
    .await;

    assert!(result.is_err());
    assert_eq!(observer.reports(), []);
}
