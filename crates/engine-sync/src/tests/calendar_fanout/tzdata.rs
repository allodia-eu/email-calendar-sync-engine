//! A new tzdata release can move an instant while no event, horizon or zone changes. The
//! expansion window names the release, so a calendar expanded under an older one is expanded
//! again rather than skipped as unchanged.

use engine_core::time::{ExpansionWindow, TzdataVersion};
use engine_recurrence::tzdata_version;
use engine_store::DerivedWrite;

use super::*;

/// What a build on an older release leaves behind: the scope's window and every occurrence row
/// it wrote name that release.
async fn expanded_by_an_older_build(store: &SqliteStore<ManualClock>, scope: &SyncScope) {
    let older = TzdataVersion::new("2025a");
    let window = store.expansion_window(scope).await.unwrap().unwrap();
    let req = LeaseRequest::new(worker(), Duration::from_mins(1));
    let claim = store.claim_sync_scope(account(), scope, req).await.unwrap();
    let mut derived = DerivedWrite::empty();
    derived.occurrences = store
        .scope_occurrences(scope, window.horizon)
        .await
        .unwrap()
        .into_iter()
        .map(|mut row| {
            row.tzdata_version = older.clone();
            row
        })
        .collect();
    store
        .apply_maintenance(&claim.lease, &derived)
        .await
        .unwrap();
    let window = ExpansionWindow::new(window.horizon, window.zone, older);
    store
        .set_expansion_window(&claim.lease, &window)
        .await
        .unwrap();
    store.release_sync_scope(claim.lease).await.unwrap();
}

async fn releases(store: &SqliteStore<ManualClock>, scope: &SyncScope) -> Vec<String> {
    let window = store.expansion_window(scope).await.unwrap().unwrap();
    store
        .scope_occurrences(scope, window.horizon)
        .await
        .unwrap()
        .iter()
        .map(|row| row.tzdata_version.to_string())
        .collect()
}

async fn expand(
    store: &SqliteStore<ManualClock>,
    window: &ExpansionWindow,
) -> crate::HorizonExpansion {
    expand_calendar_horizon(
        store,
        &account(),
        worker(),
        Duration::from_mins(1),
        window.horizon,
        &window.zone,
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn a_new_release_re_expands_a_calendar_whose_window_is_otherwise_unchanged() {
    let provider = FakeDav::with(&[("home", "h1", &[("evt-home", 2)])]);
    let store = SqliteStore::open_in_memory(clock()).unwrap();
    sync(&provider, &store).await;
    let scope = provider.event_scope(&account(), &cal("home"));
    let current = store.expansion_window(&scope).await.unwrap().unwrap();
    assert_eq!(
        current.tzdata,
        tzdata_version(),
        "a first sync names its release"
    );

    expanded_by_an_older_build(&store, &scope).await;
    assert_eq!(releases(&store, &scope).await, ["2025a"]);

    // The launch on the new release asks for the very horizon and zone the calendar holds.
    let expanded = expand(&store, &current).await;
    assert_eq!(
        expanded.skipped, 0,
        "an older release is not 'already expanded'"
    );
    assert_eq!(expanded.occurrences, 1);
    assert_eq!(
        store.expansion_window(&scope).await.unwrap(),
        Some(current.clone()),
        "the window now names this build's release"
    );
    assert_eq!(
        releases(&store, &scope).await,
        [tzdata_version().to_string()]
    );

    // And from then on the same window is skipped again.
    assert_eq!(expand(&store, &current).await.skipped, 1);
}

#[tokio::test]
async fn a_calendar_first_synced_after_a_new_release_names_that_release() {
    let provider = FakeDav::with(&[("home", "h1", &[("evt-home", 2)])]);
    let store = SqliteStore::open_in_memory(clock()).unwrap();
    sync(&provider, &store).await;
    let home = provider.event_scope(&account(), &cal("home"));
    expanded_by_an_older_build(&store, &home).await;

    // A calendar added now starts from the account's window, but a first sync expands every
    // one of its events under this build: copying the older release would only cost it a
    // second expansion it does not need.
    provider.put("later", "l1", &[("evt-later", 5)]);
    sync(&provider, &store).await;
    let later = provider.event_scope(&account(), &cal("later"));
    let seeded = store.expansion_window(&later).await.unwrap().unwrap();
    let older = store.expansion_window(&home).await.unwrap().unwrap();
    assert_eq!(seeded.horizon, older.horizon);
    assert_eq!(seeded.tzdata, tzdata_version());
    assert_eq!(older.tzdata.as_str(), "2025a", "a sync moves no window");

    let expanded = expand(&store, &seeded).await;
    assert_eq!(
        expanded.skipped, 1,
        "only the calendar on the older release"
    );
    assert_eq!(
        releases(&store, &home).await,
        [tzdata_version().to_string()]
    );
}
