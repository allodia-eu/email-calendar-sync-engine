//! A message whose stored date lies ahead of the device's clock, in a store file an earlier build
//! wrote: opening the store leaves it, and writing the message again brings it back.

use core::time::Duration;

use engine_core::{
    ids::{AccountId, MailboxId, MessageId},
    mail::Message,
    membership::Memberships,
    search_index::project_message,
    sync::{JmapDataType, SyncScope, SyncState, SyncUpdate},
};
use engine_store::{
    ApplyBatch, DerivedWrite, LeaseRequest, MailSelector, ManualClock, Store, StoreRead, WorkerId,
};
use store_sqlite::SqliteStore;

fn open(path: &std::path::Path, now: &str) -> SqliteStore<ManualClock> {
    let clock = ManualClock::new(now.parse().expect("valid instant"));
    SqliteStore::open(path, clock).expect("open file store")
}

fn account() -> AccountId {
    AccountId::try_from("acct").expect("valid account")
}

/// Stores one message per `(id, arrival the server gave)`.
async fn store_mail(store: &SqliteStore<ManualClock>, mail: &[(&str, Option<&str>)]) {
    let scope = SyncScope::JmapType {
        account: account(),
        data_type: JmapDataType::Email,
    };
    let messages: Vec<Message> = mail
        .iter()
        .map(|(id, received)| {
            let mut message = Message::new(
                MessageId::try_from(*id).expect("valid id"),
                Memberships::of_one(MailboxId::try_from("inbox").expect("valid id")),
            );
            message.received_at = received.map(|at| at.parse().expect("valid instant"));
            message
        })
        .collect();
    let mut derived = DerivedWrite::empty();
    for message in &messages {
        derived.push_mail(project_message(message));
    }
    let request = LeaseRequest::new(WorkerId::new("w"), Duration::from_mins(5));
    let claim = store
        .claim_sync_scope(account(), &scope, request)
        .await
        .expect("claim");
    let update = SyncUpdate::delta(messages, vec![]);
    let cursor = SyncState::new("cursor-1");
    store
        .apply_sync_update(
            &claim.lease,
            ApplyBatch::new(&update, &derived, &[], &cursor),
        )
        .await
        .expect("apply");
    store
        .release_sync_scope(claim.lease)
        .await
        .expect("release");
}

/// The list, newest first, and the folder's own list, which reads a copy of the date.
async fn dates(store: &SqliteStore<ManualClock>) -> Vec<(String, String)> {
    let mut lists = Vec::new();
    let inbox = [(
        account(),
        MailboxId::try_from("inbox").expect("a valid mailbox id"),
    )];
    for select in [MailSelector::Newest, MailSelector::FiledIn(&inbox, None)] {
        let rows = store
            .list_mail(&[account()], select, usize::MAX)
            .await
            .expect("list");
        lists.push(
            rows.iter()
                .map(|row| {
                    let date = row.mail.date_utc.expect("dated").to_string();
                    (row.mail.key.as_str().to_owned(), date)
                })
                .collect::<Vec<_>>(),
        );
    }
    assert_eq!(lists[0], lists[1]);
    lists.remove(0)
}

#[tokio::test]
async fn a_date_ahead_that_no_server_gave_comes_back_when_the_message_is_written_again() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("store.db");
    let mail = [
        ("header-ahead", None),
        ("header-behind", None),
        ("server-ahead", Some("2031-06-01T00:00:00Z")),
        ("server", Some("2025-06-01T00:00:00Z")),
    ];
    store_mail(&open(&path, "2026-01-01T00:00:00Z"), &mail).await;
    // The rows as a build that let the `Date` header stand in left them.
    let raw = rusqlite::Connection::open(&path).expect("raw open");
    for (id, date) in [
        ("header-ahead", "2031-01-01T00:00:00.000000000Z"),
        ("header-behind", "2024-01-01T00:00:00.000000000Z"),
    ] {
        let changed = raw
            .execute(
                "UPDATE message SET date_utc = ?2 WHERE provider_key = ?1",
                [id, date],
            )
            .expect("rewrite the date");
        assert_eq!(changed, 1);
    }
    drop(raw);

    let entry = |id: &str, date: &str| (id.to_owned(), date.to_owned());
    let store = open(&path, "2026-02-01T00:00:00Z");
    let unchanged = [
        entry("server-ahead", "2031-06-01T00:00:00Z"),
        entry("header-ahead", "2031-01-01T00:00:00Z"),
        entry("server", "2025-06-01T00:00:00Z"),
        entry("header-behind", "2024-01-01T00:00:00Z"),
    ];
    assert_eq!(dates(&store).await, unchanged);

    store_mail(&store, &mail).await;
    let written_again = [
        entry("server-ahead", "2031-06-01T00:00:00Z"),
        entry("header-ahead", "2026-02-01T00:00:00Z"),
        entry("server", "2025-06-01T00:00:00Z"),
        entry("header-behind", "2024-01-01T00:00:00Z"),
    ];
    assert_eq!(dates(&store).await, written_again);
}
