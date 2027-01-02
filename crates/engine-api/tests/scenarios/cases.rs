//! The scenarios themselves. The simulated provider, fixtures and helpers they reach via
//! `super::` live in the crate root beside this file.
//!
//! Split out to keep both inside the 500-line limit. Reached through `#[path]`, because a
//! `tests/NAME.rs` *is* a crate root and a nested file is not a module of it by default.

use super::*;

#[tokio::test]
async fn cold_add_streams_newest_first_and_resumes_after_a_kill() {
    let engine = Engine::open_in_memory().unwrap();
    let provider = SimProvider::new(messages(9), 3);
    // The app is "killed" after two committed chunks (six messages).
    provider.fail_after(2);

    let view = Mutex::new(ClientView::default());
    let observer = |commit: &SyncCommit<'_>| view.lock().unwrap().apply(commit);

    // First run: the streamed sync surfaces mail chunk by chunk, then the kill aborts it.
    let killed = engine
        .sync_mail(
            core::slice::from_ref(&provider),
            &account(),
            responsive(),
            &observer,
        )
        .await;
    assert!(
        !killed.is_ok(),
        "the mid-stream failure surfaces as an error"
    );
    // Yet the six committed messages are durable and already in the client's view —
    // the newest first (m0 is the newest).
    assert_eq!(view.lock().unwrap().len(), 6, "committed rows are visible");
    assert_eq!(
        view.lock().unwrap().subjects.get(&key("m0")),
        Some(&"Subject 0".to_owned()),
        "the newest message rendered first"
    );

    // Resume: a fresh, healthy connection picks up from the checkpoint — it must be
    // handed the watermark cursor, not restart from the newest.
    let resumed = SimProvider::new(messages(9), 3);
    let report = engine
        .sync_mail(
            core::slice::from_ref(&resumed),
            &account(),
            responsive(),
            &observer,
        )
        .await;
    assert_eq!(
        report.upserted(),
        3,
        "only the remaining three were fetched"
    );
    assert_eq!(
        *resumed.starts.lock().unwrap(),
        vec![6],
        "the resume started at the checkpoint (index 6), not 0"
    );
    // All nine are now present in the store and the client's view.
    assert_eq!(view.lock().unwrap().len(), 9);
    assert_eq!(
        engine.mail_window(&[account()], 100).await.unwrap().len(),
        9
    );
}

#[tokio::test]
async fn warm_start_paints_cached_mail_offline_then_syncs() {
    // A prior session synced the account; a fresh session opens the same store.
    let engine = Engine::open_in_memory().unwrap();
    let provider = SimProvider::new(messages(5), 2);
    engine
        .sync_mail(
            core::slice::from_ref(&provider),
            &account(),
            responsive(),
            &no_observer(),
        )
        .await;

    // Now offline. The warm-start read still paints the cached mail with no provider
    // call — the instant, offline-first list.
    provider.set_offline(true);
    let cached = engine.mail_window(&[account()], 50).await.unwrap();
    assert_eq!(cached.len(), 5, "cached mail renders offline");
    assert_eq!(engine.mailboxes(&account()).await.unwrap().len(), 1);

    // A background sync while offline degrades gracefully (an error the host ignores),
    // leaving the cached view intact.
    let offline_sync = engine
        .sync_mail(
            core::slice::from_ref(&provider),
            &account(),
            responsive(),
            &no_observer(),
        )
        .await;
    assert!(
        !offline_sync.is_ok(),
        "an offline sync fails, it does not corrupt state"
    );
    assert_eq!(engine.mail_window(&[account()], 50).await.unwrap().len(), 5);

    // Back online, a sync reconciles without disturbing the cache count.
    provider.set_offline(false);
    engine
        .sync_mail(
            core::slice::from_ref(&provider),
            &account(),
            responsive(),
            &no_observer(),
        )
        .await;
    assert_eq!(engine.mail_window(&[account()], 50).await.unwrap().len(), 5);
}

#[tokio::test]
async fn live_push_surfaces_new_mail_immediately() {
    let engine = Engine::open_in_memory().unwrap();
    let provider = SimProvider::new(messages(3), 3);
    let view = Mutex::new(ClientView::default());
    let observer = |commit: &SyncCommit<'_>| view.lock().unwrap().apply(commit);

    // Initial sync fills the view.
    engine
        .sync_mail(
            core::slice::from_ref(&provider),
            &account(),
            responsive(),
            &observer,
        )
        .await;
    assert_eq!(view.lock().unwrap().len(), 3);

    // A watcher fires (new mail arrived). The host runs the scope's normal sync; the
    // delta commits the new message and the change event carries it, so the client
    // splices it in with no whole-list re-query.
    provider.deliver(message("m-new", "Fresh mail", "2026-06-16T09:00:00Z"));
    let report = engine
        .sync_mail(
            core::slice::from_ref(&provider),
            &account(),
            responsive(),
            &observer,
        )
        .await;
    assert_eq!(report.upserted(), 1);
    assert_eq!(
        view.lock().unwrap().len(),
        4,
        "the new message appeared immediately"
    );
    assert_eq!(
        view.lock().unwrap().subjects.get(&key("m-new")),
        Some(&"Fresh mail".to_owned())
    );
}

#[tokio::test]
async fn startup_loads_the_initial_page_well_under_500ms() {
    // A large cached mailbox (the perf-sensitive warm start). Seed it, then time the
    // initial-page read a host does on launch.
    let engine = Engine::open_in_memory().unwrap();
    let provider = SimProvider::new(messages(5_000), 500);
    engine
        .sync_mail(
            core::slice::from_ref(&provider),
            &account(),
            StreamTuning::bulk(),
            &no_observer(),
        )
        .await;

    let started = Instant::now();
    let page = engine.mail_window(&[account()], 50).await.unwrap();
    let elapsed = started.elapsed();
    assert_eq!(page.len(), 50, "the initial page of 50 loaded");
    assert!(
        elapsed.as_millis() < 500,
        "initial page load took {elapsed:?}, over the 500ms startup budget"
    );
}

#[tokio::test]
async fn missing_body_work_list_shrinks_as_a_warm_pass_fetches() {
    let engine = Engine::open_in_memory().unwrap();
    let provider = SimProvider::new(messages(5), 5);
    engine
        .sync_mail(
            core::slice::from_ref(&provider),
            &account(),
            responsive(),
            &no_observer(),
        )
        .await;

    // A metadata-only sync leaves every body unwarmed — the work list is the whole
    // window, newest first (m0), same ranking as the windowed read.
    let missing = engine.mail_missing_body(&[account()], 50).await.unwrap();
    assert_eq!(missing.len(), 5);
    assert_eq!(missing[0].mail.subject.as_deref(), Some("Subject 0"));

    // Warm the two newest — the work list drops exactly those and keeps ranking.
    warm(&engine, &provider, &missing[..2]).await;
    let rest = engine.mail_missing_body(&[account()], 50).await.unwrap();
    assert_eq!(rest.len(), 3);
    assert_eq!(rest[0].mail.subject.as_deref(), Some("Subject 2"));

    // The cap keeps the newest *missing*, not just the newest.
    let capped = engine.mail_missing_body(&[account()], 1).await.unwrap();
    assert_eq!(capped.len(), 1);
    assert_eq!(capped[0].mail.subject.as_deref(), Some("Subject 2"));

    // A fully-warm window returns an empty work list.
    warm(&engine, &provider, &rest).await;
    assert_eq!(
        engine.mail_missing_body(&[account()], 50).await.unwrap(),
        []
    );
}

/// Fetches each row's body, resolving the whole message the fetch needs from its key — the shape
/// a host's warming pass has, now that the work list is rows rather than objects.
pub(super) async fn warm(
    engine: &Engine,
    provider: &SimProvider,
    rows: &[engine_api::MailListRow],
) {
    for row in rows {
        let message = engine
            .messages_by_keys(&account(), core::slice::from_ref(&row.mail.key))
            .await
            .unwrap();
        engine
            .message_body(provider, &account(), &message[0])
            .await
            .unwrap();
    }
}

fn key(value: &str) -> ProviderKey {
    ProviderKey::new(value).unwrap()
}

/// A no-op observer for syncs whose progress a test does not inspect.
pub(super) fn no_observer() -> impl engine_api::SyncObserver {
    engine_api::IgnoreCommits
}

#[tokio::test]
async fn warming_a_body_fills_the_list_snippet_a_provider_never_sent() {
    // IMAP sends no server snippet, so a synced row has an empty preview and the list shows
    // sender and subject with nothing under them. The snippet has to be derived from the body,
    // and the body warming pass is the one place every message's body passes through —
    // a backfill's rows, a delta's arrival and an on-demand open all end up here.
    //
    // This is the bug the first real cold sync surfaced: 5,022 of 5,022 IMAP rows had no
    // preview, while every provider-supplied one did.
    let engine = Engine::open_in_memory().unwrap();
    let provider = SimProvider::new(messages(3), 3);
    engine
        .sync_mail(
            core::slice::from_ref(&provider),
            &account(),
            responsive(),
            &no_observer(),
        )
        .await;

    let before = engine.mail_window(&[account()], 10).await.unwrap();
    assert_eq!(before.len(), 3);
    assert!(
        before.iter().all(|row| row.mail.preview.is_none()),
        "the fake sends no snippet, so the sync cannot have invented one"
    );

    warm(&engine, &provider, &before).await;

    let after = engine.mail_window(&[account()], 10).await.unwrap();
    assert!(
        after
            .iter()
            .all(|row| row.mail.preview.as_deref() == Some("warmed body")),
        "every warmed row carries the snippet its body yielded: {:?}",
        after
            .iter()
            .map(|r| r.mail.preview.clone())
            .collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn a_server_supplied_snippet_is_left_alone_and_costs_no_derivation() {
    // JMAP, Graph and Gmail all send a snippet, so for them warming a body must be a field test
    // and nothing more — no walking the body, no store round trip. The observable half is that
    // the server's text survives: deriving over it would replace every provider's snippet with
    // ours, quietly, on the first body read.
    let engine = Engine::open_in_memory().unwrap();
    let mut sent = messages(2);
    for message in &mut sent {
        message.preview = Some("the server's own words".to_owned());
    }
    let provider = SimProvider::new(sent, 2);
    engine
        .sync_mail(
            core::slice::from_ref(&provider),
            &account(),
            responsive(),
            &no_observer(),
        )
        .await;

    let rows = engine.mail_window(&[account()], 10).await.unwrap();
    assert_eq!(rows.len(), 2);
    warm(&engine, &provider, &rows).await;

    let after = engine.mail_window(&[account()], 10).await.unwrap();
    assert!(
        after
            .iter()
            .all(|row| row.mail.preview.as_deref() == Some("the server's own words")),
        "a warmed body must not overwrite the provider's snippet: {:?}",
        after
            .iter()
            .map(|r| r.mail.preview.clone())
            .collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn narrowing_depth_reclaims_the_body_and_blob_of_the_mail_it_drops() {
    // Sync depth is the retention policy, so the space a narrower window frees is the
    // point of it — and the caches are the bulk of that space, not the metadata rows.
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("engine.sqlite");
    let engine = Engine::open(&db, None).unwrap();
    let provider = SimProvider::new(
        vec![
            message("old", "Old", "2026-01-15T09:00:00Z"),
            message("recent", "Recent", "2026-06-20T09:00:00Z"),
        ],
        2,
    );
    engine
        .sync_mail(
            core::slice::from_ref(&provider),
            &account(),
            responsive(),
            &no_observer(),
        )
        .await;

    // Warm both: each caches its text in SQLite and its raw source as a blob on disk.
    let rows = engine.mail_missing_body(&[account()], 50).await.unwrap();
    warm(&engine, &provider, &rows).await;
    assert_eq!(source_blobs(&db), 2);

    // Narrow the window past the January message, with no provider round trip.
    let floor = engine_core::time::CalendarDate::new(2026, 4, 1).unwrap();
    let pruned = engine
        .prune_account_mail_outside_window(&account(), SyncWindow::since(floor))
        .await
        .unwrap();
    assert_eq!(pruned.messages_removed, 1);

    age_blobs(&db);
    let swept = engine.sweep_unreferenced_blobs().await.unwrap();

    // Exactly the dropped message's blob is gone; the survivor keeps its file and stays
    // warm, so the sweep took the orphan rather than the cache.
    assert_eq!(swept.blobs_removed, 1);
    assert!(swept.bytes_reclaimed > 0, "freed no bytes");
    assert_eq!(source_blobs(&db), 1);
    assert!(
        engine
            .mail_missing_body(&[account()], 50)
            .await
            .unwrap()
            .is_empty(),
        "the surviving message lost its cached body"
    );
}

/// The raw-source blob files beside `db`.
pub(super) fn source_blobs(db: &std::path::Path) -> usize {
    let mut root = db.file_name().unwrap().to_os_string();
    root.push(".blobs");
    std::fs::read_dir(db.with_file_name(root).join("sources"))
        .map(|entries| entries.filter_map(Result::ok).count())
        .unwrap_or_default()
}

/// Backdates the blobs past the sweep's grace period — which exists because a blob is
/// written before the row naming it, so one written moments ago may be mid-write. A test
/// that did not do this would prove only that the grace period works.
pub(super) fn age_blobs(db: &std::path::Path) {
    let stale = std::time::SystemTime::now() - std::time::Duration::from_hours(1);
    let mut root = db.file_name().unwrap().to_os_string();
    root.push(".blobs");
    for entry in std::fs::read_dir(db.with_file_name(root).join("sources"))
        .unwrap()
        .flatten()
    {
        std::fs::set_times(entry.path(), std::fs::FileTimes::new().set_modified(stale)).unwrap();
    }
}

/// The `has_attachment` of each listed row, by key.
async fn paperclips(engine: &Engine) -> Vec<(String, bool)> {
    let mut rows: Vec<(String, bool)> = engine
        .mail_window(&[account()], 10)
        .await
        .unwrap()
        .into_iter()
        .map(|row| (row.mail.key.as_str().to_owned(), row.mail.has_attachment))
        .collect();
    rows.sort();
    rows
}

#[tokio::test]
async fn every_road_that_reads_a_source_settles_the_rows_paperclip() {
    // A provider's flag is a guess made without the bytes: Gmail's metadata read has no parts
    // tree, so it never sets one, and a server's own rule may count what the opened message
    // does not list. Whatever reads the source answers it, and it stays answered.
    let mut guessed = messages(3);
    guessed[2].has_attachment = true; // the server says m2 has one; its source has none
    let engine = Engine::open_in_memory().unwrap();
    let provider = SimProvider::new(guessed.clone(), 3);
    for key in ["m0", "m1"] {
        provider.attach_file(key);
    }
    engine
        .sync_mail(
            core::slice::from_ref(&provider),
            &account(),
            responsive(),
            &no_observer(),
        )
        .await;
    // m0 is opened, m1 has its attachments listed, m2 is warmed in the background.
    let m0 = engine
        .messages_by_keys(&account(), &[key("m0")])
        .await
        .unwrap();
    engine
        .message_body(&provider, &account(), &m0[0])
        .await
        .unwrap();
    let m1 = engine
        .messages_by_keys(&account(), &[key("m1")])
        .await
        .unwrap();
    assert_eq!(
        engine
            .message_attachments(&provider, &account(), &m1[0])
            .await
            .unwrap()
            .len(),
        1
    );
    let m2 = engine
        .messages_by_keys(&account(), &[key("m2")])
        .await
        .unwrap();
    let warmed: Vec<_> =
        futures_util::StreamExt::collect(engine.warm_message_sources(&provider, &account(), &m2))
            .await;
    assert!(warmed.iter().all(|(_, outcome)| outcome.is_ok()));
    let settled = vec![
        ("m0".to_owned(), true),
        ("m1".to_owned(), true),
        ("m2".to_owned(), false),
    ];
    assert_eq!(paperclips(&engine).await, settled);

    // The server sends its guesses again; the sources already answered.
    for message in guessed {
        provider.deliver(message);
    }
    engine
        .sync_mail(
            core::slice::from_ref(&provider),
            &account(),
            responsive(),
            &no_observer(),
        )
        .await;
    assert_eq!(paperclips(&engine).await, settled);
    // An opened message agrees with its row, not with the payload's guess.
    let opened = engine.messages_by_keys(&account(), &[key("m2")]).await;
    assert!(!opened.unwrap()[0].has_attachment);
}
