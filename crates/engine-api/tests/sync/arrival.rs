//! A message the server gave no readable arrival for, through the facade a host drives: it
//! arrived when this device first stored it, for every read, and it stays so.

use engine_api::{Engine, UtcDateTime};

use super::*;

/// `id`, which the server gave no arrival for and whose sender dated it `sent`.
fn without_arrival(id: &str, sent: &str) -> Message {
    let mut message = message(id, "a", id);
    message.sent_at = Some(sent.parse().unwrap());
    message
}

fn provider(messages: Vec<Message>) -> FakeProvider {
    FakeProvider {
        messages,
        ..FakeProvider::new()
    }
}

async fn sync(engine: &Engine, provider: &FakeProvider) {
    engine
        .sync_mail(
            core::slice::from_ref(provider),
            &account(),
            plain(),
            &quiet(),
        )
        .await;
}

/// The arrival of `key` as an opened message has it, which its list row agrees with.
async fn arrival(engine: &Engine, key: &str) -> UtcDateTime {
    let keys = [ProviderKey::new(key).unwrap()];
    let opened = engine.messages_by_keys(&account(), &keys).await.unwrap();
    let rows = engine.mail_by_keys(&account(), &keys).await.unwrap();
    assert_eq!(opened[0].received_at, rows[0].mail.date_utc);
    opened[0]
        .received_at
        .expect("a stored message has an arrival")
}

#[tokio::test]
async fn the_date_header_is_no_arrival_and_the_first_storing_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("engine.sqlite");
    let engine = Engine::open(&db, None).unwrap();
    let ahead = provider(vec![
        without_arrival("ahead", "2093-01-01T00:00:00Z"),
        without_arrival("behind", "1993-01-01T00:00:00Z"),
        dated_message("dated", "dated@h", &[], "2026-01-01T00:00:00Z"),
    ]);
    sync(&engine, &ahead).await;
    let first = arrival(&engine, "ahead").await;
    assert_eq!(arrival(&engine, "behind").await, first);
    assert!(first > "2026-01-01T00:00:00Z".parse().unwrap());
    assert!(first < "2093-01-01T00:00:00Z".parse().unwrap());

    // What the sender wrote is still there, as what it is.
    let keys = [ProviderKey::new("ahead").unwrap()];
    let opened = engine.messages_by_keys(&account(), &keys).await.unwrap();
    assert_eq!(
        opened[0].sent_at,
        Some("2093-01-01T00:00:00Z".parse().unwrap())
    );

    // A search by date finds both by that arrival.
    let found = engine
        .search_mail(&account(), "after:2026-01-02 before:2093-01-01", 10)
        .await
        .unwrap();
    assert_eq!(found.keys().len(), 2);

    // A restart and a full re-read leave it where it was.
    drop(engine);
    let engine = Engine::open(&db, None).unwrap();
    engine.clear_mail_cursors(&account()).await.unwrap();
    tokio::time::sleep(core::time::Duration::from_millis(1100)).await;
    sync(&engine, &ahead).await;
    assert_eq!(arrival(&engine, "ahead").await, first);
}

#[tokio::test]
async fn a_depth_reduction_prune_keeps_a_message_without_an_arrival() {
    // A sync admits such a message whatever the window. Removed here, the next one would store it
    // anew and it would arrive again.
    let engine = Engine::open_in_memory().unwrap();
    sync(
        &engine,
        &provider(vec![
            without_arrival("unknown", "1993-01-01T00:00:00Z"),
            dated_message("dated", "dated@h", &[], "2026-01-01T00:00:00Z"),
        ]),
    )
    .await;
    let first = arrival(&engine, "unknown").await;

    // A floor past today: the message's own date on this device is outside it too.
    let floor = engine_api::CalendarDate::new(2093, 1, 1).unwrap();
    let report = engine
        .prune_account_mail_outside_window(&account(), SyncWindow::since(floor))
        .await
        .unwrap();
    assert_eq!(report.messages_removed, 1, "the dated one");
    assert_eq!(arrival(&engine, "unknown").await, first);
}
